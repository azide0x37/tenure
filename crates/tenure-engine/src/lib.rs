//! Runs dump instances and answers questions about the results.
//!
//! The engine owns two threads. The **worker** takes one run at a time from the queue —
//! analysis is memory-bound, and the analyzer already parallelises inside a run. The **query**
//! thread answers interactive questions against finished runs, so inspecting yesterday's event
//! never waits behind today's. Everything comes back through one sink as [`EngineEvent`]s.
//! See DESIGN.md §5.

pub mod analysis;
pub mod cache;
pub mod demo;
pub mod disk;
pub mod memory;
pub mod model;
mod pipeline;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use tenure_core::instance::InstanceId;
use tenure_core::report::RunReport;
use tenure_core::{JobId, Progress, RunRequest, Stage};

pub use model::{Answer, HeapModel, Query, RetainedDrop};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Where generated HPROFs, unwrapped members and disk-backed indexes go.
    pub cache_dir: PathBuf,
    /// Produce plausible synthetic results instead of reading files. For interface work and
    /// screenshots; never set in a release build's default path.
    pub demo: bool,
    /// Physical memory the storage choice is based on. `None` reads it from the system.
    pub physical_memory_bytes: Option<u64>,
    /// Upper bound for the run directories under `cache_dir`; least recently used go first.
    pub cache_cap_bytes: u64,
}

/// `Settings::cache_cap_gib`'s default, in bytes.
pub const DEFAULT_CACHE_CAP_BYTES: u64 = 30 * 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Progress { job: JobId, instance: InstanceId, progress: Progress },
    /// Some of the report is ready (capture facts, then the shallow histogram).
    Partial { job: JobId, instance: InstanceId, report: Arc<RunReport> },
    Finished { job: JobId, instance: InstanceId, revision: u32, report: Arc<RunReport> },
    Failed { job: JobId, instance: InstanceId, revision: u32, error: String },
    Cancelled { job: JobId, instance: InstanceId },
    Answer { ticket: u64, job: JobId, answer: Answer },
}

type Sink = Arc<dyn Fn(EngineEvent) + Send + Sync>;
type Models = Arc<Mutex<HashMap<JobId, Loaded>>>;
/// Run directories that must survive pruning: the running job's and every loaded model's,
/// each with its cross-process claim (`cache::reserve`). A model's entry goes when the model
/// itself is dropped (see [`Retained`]), not when it is forgotten: a query may still be using
/// it, and on Windows its files cannot be deleted while they are mapped.
type Held = Arc<Mutex<HashMap<JobId, cache::Claim>>>;

/// A finished run's model and when it was last used, for releasing the least recently used
/// one when a new analysis needs its memory reservation.
struct Loaded {
    model: Arc<dyn HeapModel>,
    used: u64,
}

/// Owns a loaded model and keeps its run directory out of pruning until the model is gone.
struct Retained {
    model: Option<Arc<dyn HeapModel>>,
    job: JobId,
    held: Held,
}

impl HeapModel for Retained {
    fn fill(&self, report: &mut tenure_core::report::RunReport) {
        if let Some(model) = &self.model {
            model.fill(report);
        }
    }
    fn answer(&self, query: &Query) -> Answer {
        match &self.model {
            Some(model) => model.answer(query),
            None => Answer::Error("That analysis is no longer loaded.".to_string()),
        }
    }
    fn answer_cancellable(&self, query: &Query, cancel: &AtomicBool) -> Answer {
        match &self.model {
            Some(model) => model.answer_cancellable(query, cancel),
            None => Answer::Error("That analysis is no longer loaded.".into()),
        }
    }

}

impl Drop for Retained {
    fn drop(&mut self) {
        // Unmap and close the index and the HPROF first, then let pruning have the directory.
        drop(self.model.take());
        self.held.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.job);
    }
}

struct Job {
    id: JobId,
    request: RunRequest,
    cancel: Arc<AtomicBool>,
}

pub struct Engine {
    jobs: Sender<Job>,
    queries: Sender<(u64, JobId, Query, Arc<AtomicBool>)>,
    query_cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    cancels: Mutex<HashMap<JobId, (InstanceId, Arc<AtomicBool>)>>,
    models: Models,
    next_job: AtomicU64,
    next_ticket: AtomicU64,
}

impl Engine {
    /// Start the engine. `sink` is called from engine threads; forward to a channel and wake
    /// the UI.
    pub fn start(config: EngineConfig, sink: impl Fn(EngineEvent) + Send + Sync + 'static) -> Engine {
        let sink: Sink = Arc::new(sink);
        let models: Models = Arc::new(Mutex::new(HashMap::new()));
        let held: Held = Arc::new(Mutex::new(HashMap::new()));
        analysis::prepare(&config.cache_dir);
        prune(&config, &held);
        // Number runs past every run directory already in the cache (an earlier session's, or
        // another Tenure's sharing the folder), so a new run never writes into one of them.
        let first_job = cache::highest_job(&config.cache_dir).saturating_add(1);

        let clock = Arc::new(AtomicU64::new(1));
        let (jobs, job_rx) = mpsc::channel::<Job>();
        {
            let (sink, models, config, held, clock) = (sink.clone(), models.clone(), config.clone(), held.clone(), clock.clone());
            thread::Builder::new()
                .name("tenure-run".into())
                .spawn(move || {
                    for job in job_rx {
                        let instance = job.request.instance;
                        let revision = job.request.revision;
                        if job.cancel.load(Ordering::Relaxed) {
                            sink(EngineEvent::Cancelled { job: job.id, instance });
                            continue;
                        }
                        let emit = {
                            let sink = sink.clone();
                            move |event: pipeline::Emit| match event {
                                pipeline::Emit::Progress(progress) => sink(EngineEvent::Progress { job: job.id, instance, progress }),
                                pipeline::Emit::Partial(report) => sink(EngineEvent::Partial { job: job.id, instance, report: Arc::new(report) }),
                            }
                        };
                        let claim = match cache::reserve(&config.cache_dir, instance.0, revision, job.id.0) {
                            Ok(claim) => claim,
                            Err(error) => {
                                sink(EngineEvent::Failed { job: job.id, instance, revision, error: format!("Cannot reserve a cache directory in {}: {error}", config.cache_dir.display()) });
                                continue;
                            }
                        };
                        let run_dir = claim.path().to_owned();
                        held.lock().unwrap().insert(job.id, claim);
                        let mut release = || release_least_recent(&models);
                        // A panic inside a reader fails that run, not the application.
                        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pipeline::run(&job.request, &config, &run_dir, &job.cancel, &emit, &mut release)))
                            .unwrap_or_else(|panic| {
                                let what = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
                                Err(format!("Tenure hit an internal error while reading this dump ({}).", what.unwrap_or_else(|| "no details".into())))
                            });
                        // Keep the model unless the run was cancelled or forgotten meanwhile.
                        // `forget` raises the flag before it looks for the model, and the check
                        // happens under the models lock, so a forgotten run is never kept.
                        let outcome = match outcome {
                            Ok((report, model)) => {
                                let model: Arc<dyn HeapModel> = Arc::new(Retained { model: Some(model), job: job.id, held: held.clone() });
                                let mut loaded = models.lock().unwrap();
                                if job.cancel.load(Ordering::Relaxed) {
                                    drop(loaded);
                                    drop(model);
                                    Err("Cancelled".to_string())
                                } else {
                                    loaded.insert(job.id, Loaded { model, used: clock.fetch_add(1, Ordering::Relaxed) });
                                    Ok(report)
                                }
                            }
                            Err(error) => {
                                held.lock().unwrap().remove(&job.id);
                                Err(error)
                            }
                        };
                        // Settle the cache before announcing the outcome, so whoever reacts to
                        // the event sees the cache as it will stay.
                        prune(&config, &held);
                        match outcome {
                            Ok(report) => {
                                sink(EngineEvent::Progress { job: job.id, instance, progress: Progress::new(Stage::Done, Some(1.0), "Done") });
                                sink(EngineEvent::Finished { job: job.id, instance, revision, report: Arc::new(report) });
                            }
                            Err(_) if job.cancel.load(Ordering::Relaxed) => sink(EngineEvent::Cancelled { job: job.id, instance }),
                            Err(error) => sink(EngineEvent::Failed { job: job.id, instance, revision, error }),
                        }
                    }
                })
                .expect("spawn run thread");
        }

        let (queries, query_rx) = mpsc::channel::<(u64, JobId, Query, Arc<AtomicBool>)>();
        let query_cancels = Arc::new(Mutex::new(HashMap::new()));
        {
            let (sink, models, flags) = (sink.clone(), models.clone(), query_cancels.clone());
            thread::Builder::new()
                .name("tenure-query".into())
                .spawn(move || {
                    for (ticket, job, query, cancel) in query_rx {
                        let model = models.lock().unwrap().get_mut(&job).map(|loaded| {
                            loaded.used = clock.fetch_add(1, Ordering::Relaxed);
                            loaded.model.clone()
                        });
                        let answer = match model {
                            Some(model) => model.answer_cancellable(&query, &cancel),
                            None => Answer::Error("That analysis is no longer loaded.".to_string()),
                        };
                        flags.lock().unwrap().remove(&ticket);
                        sink(EngineEvent::Answer { ticket, job, answer });
                    }
                })
                .expect("spawn query thread");
        }

        Engine { jobs, queries, query_cancels, cancels: Mutex::new(HashMap::new()), models, next_job: AtomicU64::new(first_job), next_ticket: AtomicU64::new(1) }
    }

    /// Queue a run. Any earlier run of the same instance that has not finished is cancelled:
    /// its inputs are out of date.
    pub fn submit(&self, request: RunRequest) -> JobId {
        let id = JobId(self.next_job.fetch_add(1, Ordering::Relaxed));
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut cancels = self.cancels.lock().unwrap();
            for (instance, flag) in cancels.values() {
                if *instance == request.instance {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            cancels.insert(id, (request.instance, cancel.clone()));
        }
        let _ = self.jobs.send(Job { id, request, cancel });
        id
    }

    pub fn cancel(&self, job: JobId) {
        if let Some((_, flag)) = self.cancels.lock().unwrap().get(&job) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Ask a question of a finished run. The answer arrives as [`EngineEvent::Answer`] with the
    /// returned ticket.
    pub fn ask(&self, job: JobId, query: Query) -> u64 {
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.query_cancels.lock().unwrap().insert(ticket, cancel.clone());
        if self.queries.send((ticket, job, query, cancel)).is_err() {
            self.query_cancels.lock().unwrap().remove(&ticket);
        }
        ticket
    }

    pub fn cancel_query(&self, ticket: u64) {
        if let Some(flag) = self.query_cancels.lock().unwrap().get(&ticket) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Release a finished run's model (its index can be gigabytes). A run that has not
    /// finished yet is cancelled: nothing could ask about its result any more.
    ///
    /// The model's files are unmapped, and its run directory becomes prunable, once no query
    /// is using it any longer (at once, normally).
    pub fn forget(&self, job: JobId) {
        if let Some((_, flag)) = self.cancels.lock().unwrap().remove(&job) {
            flag.store(true, Ordering::Relaxed);
        }
        let model = self.models.lock().unwrap().remove(&job);
        drop(model);
    }
}

/// Unload the least recently used model so a new analysis can be admitted. Waits briefly for
/// a query still using it, so its memory reservation is really gone when this returns.
/// `false` when nothing is loaded.
///
/// The interface is not told: asking the released run answers "That analysis is no longer
/// loaded.", and the instance needs to be analysed again.
fn release_least_recent(models: &Models) -> bool {
    let victim = {
        let mut loaded = models.lock().unwrap();
        let job = loaded.iter().min_by_key(|(_, l)| l.used).map(|(job, _)| *job);
        job.and_then(|job| loaded.remove(&job).map(|l| (job, l.model)))
    };
    let Some((job, model)) = victim else { return false };
    log::info!("Releasing the result of run {} to make room for a new analysis", job.0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while Arc::strong_count(&model) > 1 && std::time::Instant::now() < deadline {
        thread::sleep(std::time::Duration::from_millis(10));
    }
    drop(model);
    true
}

/// Keep the cache under its cap without touching the running job or any loaded model.
fn prune(config: &EngineConfig, held: &Held) {
    let protected: HashSet<PathBuf> = held.lock().unwrap().values().map(|claim| claim.path().to_owned()).collect();
    match cache::prune(&config.cache_dir, config.cache_cap_bytes, &protected) {
        Ok(pruned) if !pruned.removed.is_empty() => log::info!("Cache: removed {} old runs, {} MB freed", pruned.removed.len(), pruned.freed_bytes / 1_000_000),
        Ok(_) => {}
        Err(e) => log::warn!("Cache could not be pruned: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;
    use tenure_core::{DumpKind, RunInputs, RunOptions};

    fn request(instance: u64) -> RunRequest {
        RunRequest {
            instance: InstanceId(instance),
            revision: 1,
            inputs: RunInputs { heap: "/dumps/heapdump.20200804.025944.3576.0002.phd".into(), heap_kind: DumpKind::Phd, javacore: None, snap: None, core: None },
            options: RunOptions::default(),
        }
    }

    #[test]
    fn a_cache_reservation_error_fails_before_the_pipeline_runs() {
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("occupied");
        std::fs::write(&cache_dir, b"original").unwrap();
        let (tx, rx) = channel();
        let engine = Engine::start(EngineConfig { cache_dir: cache_dir.clone(), demo: true, physical_memory_bytes: None, cache_cap_bytes: 0 }, move |event| {
            let _ = tx.send(event);
        });
        let job = engine.submit(request(1));
        assert!(matches!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), EngineEvent::Failed { job: failed, error, .. }
            if failed == job && error.contains("Cannot reserve")));
        assert_eq!(std::fs::read(cache_dir).unwrap(), b"original");
    }

    #[test]
    fn a_demo_run_reports_progress_partials_and_answers() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = channel();
        let engine = Engine::start(EngineConfig { cache_dir: dir.path().into(), demo: true, physical_memory_bytes: None, cache_cap_bytes: DEFAULT_CACHE_CAP_BYTES }, move |e| {
            let _ = tx.send(e);
        });
        let job = engine.submit(request(1));
        let (mut progress, mut partials, mut finished) = (0, 0, None);
        while finished.is_none() {
            match rx.recv_timeout(Duration::from_secs(20)).expect("engine event") {
                EngineEvent::Progress { .. } => progress += 1,
                EngineEvent::Partial { .. } => partials += 1,
                EngineEvent::Finished { job: j, report, .. } => finished = Some((j, report)),
                other => panic!("{other:?}"),
            }
        }
        let (j, report) = finished.unwrap();
        assert_eq!(j, job);
        assert!(progress > 10 && partials >= 2);
        assert!(report.retained_ready && !report.histogram.is_empty());

        let ticket = engine.ask(job, Query::Dominated { object: None });
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            EngineEvent::Answer { ticket: t, answer: Answer::Objects(rows), .. } => {
                assert_eq!(t, ticket);
                assert!(!rows.is_empty());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn resubmitting_an_instance_cancels_its_earlier_run() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = channel();
        let engine = Engine::start(EngineConfig { cache_dir: dir.path().into(), demo: true, physical_memory_bytes: None, cache_cap_bytes: DEFAULT_CACHE_CAP_BYTES }, move |e| {
            let _ = tx.send(e);
        });
        let first = engine.submit(request(7));
        let second = engine.submit(request(7));
        let (mut cancelled, mut finished) = (false, false);
        while !finished {
            match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                EngineEvent::Cancelled { job, .. } => cancelled |= job == first,
                EngineEvent::Finished { job, .. } => finished = job == second,
                EngineEvent::Failed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
        assert!(cancelled);
    }

    #[test]
    fn cancelling_a_running_query_releases_the_worker_for_the_next_ticket() {
        struct WaitingModel(Sender<()>);
        impl HeapModel for WaitingModel {
            fn fill(&self, _: &mut RunReport) {}
            fn answer(&self, _: &Query) -> Answer { Answer::Objects(Vec::new()) }
            fn answer_cancellable(&self, query: &Query, cancel: &AtomicBool) -> Answer {
                if !matches!(query, Query::HeapQl { .. }) { return self.answer(query); }
                self.0.send(()).unwrap();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !cancel.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(cancel.load(Ordering::Relaxed));
                Answer::Error("Query cancelled".into())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let (tx, events) = channel();
        let (started, waiting) = channel();
        let engine = Engine::start(EngineConfig { cache_dir: dir.path().into(), demo: true, physical_memory_bytes: None, cache_cap_bytes: 0 }, move |e| { let _ = tx.send(e); });
        let job = JobId(1);
        engine.models.lock().unwrap().insert(job, Loaded { model: Arc::new(WaitingModel(started)), used: 1 });
        let first = engine.ask(job, Query::HeapQl { text: "SELECT * FROM instances".into(), page: 0, page_size: 1 });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = engine.ask(job, Query::Dominated { object: None });
        engine.cancel_query(first);
        assert!(matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::Answer { ticket, answer: Answer::Error(e), .. } if ticket == first && e.contains("cancelled")));
        assert!(matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), EngineEvent::Answer { ticket, answer: Answer::Objects(_), .. } if ticket == second));
    }
}
