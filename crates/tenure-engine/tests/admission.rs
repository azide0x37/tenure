//! Loaded results and the memory budget.
//!
//! Every loaded result keeps a memory reservation in the analyzer's admission records, so the
//! reservations add up as results stay open. When a new analysis would be refused, the engine
//! releases the least recently used result and tries again before it reports a failure.
//! A dump that is more than the computer can analyse at all, or more than its disk can hold,
//! closes nothing and still gets its class list.
//!
//! The memory figures are overridden process-wide, so this file is its own test binary with a
//! single test.

use std::path::{Path, PathBuf};

#[path = "../../../test-support/fixtures.rs"]
mod fixtures;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use hprof_analyzer::indexed::storage::{admission_headroom, override_memory_limits};
use tenure_core::instance::InstanceId;
use tenure_core::report::RunReport;
use tenure_core::{DumpKind, JobId, RunInputs, RunOptions, RunRequest};
use tenure_engine::{Answer, Engine, EngineConfig, EngineEvent, Query, DEFAULT_CACHE_CAP_BYTES};

fn fixture(name: &str) -> Option<PathBuf> {
    let path = fixtures::root().join("browser-test").join(name);
    path.is_file().then_some(path).or_else(|| {
        eprintln!("note: {name} is not present; skipping");
        None
    })
}

/// Total and available memory such that the admission ceiling (three quarters of the total)
/// is `ceiling` give or take two bytes, and availability never binds.
fn limits(ceiling: u64) -> Option<(u64, u64)> {
    let total = ceiling.div_ceil(3) * 4;
    Some((total, total))
}

struct Harness {
    engine: Engine,
    events: Receiver<EngineEvent>,
    _cache: tempfile::TempDir,
}

enum Outcome {
    Finished(JobId, std::sync::Arc<RunReport>, Vec<String>),
    /// The message, and the last partial report published before it.
    Failed(String, Option<std::sync::Arc<RunReport>>),
}

impl Harness {
    fn run(&self, path: &Path, instance: u64) -> Outcome {
        let request = RunRequest {
            instance: InstanceId(instance),
            revision: 1,
            inputs: RunInputs { heap: path.to_path_buf(), heap_kind: DumpKind::Hprof, javacore: None, snap: None, core: None },
            options: RunOptions::default(),
        };
        let job = self.engine.submit(request);
        let mut details = Vec::new();
        let mut partial = None;
        loop {
            match self.events.recv_timeout(Duration::from_secs(600)).expect("engine event") {
                EngineEvent::Progress { job: j, progress, .. } if j == job => details.push(progress.detail.clone()),
                EngineEvent::Finished { job: j, report, .. } if j == job => return Outcome::Finished(job, report, details),
                EngineEvent::Partial { job: j, report, .. } if j == job => partial = Some(report),
                EngineEvent::Failed { job: j, error, .. } if j == job => return Outcome::Failed(error, partial),
                EngineEvent::Cancelled { job: j, .. } if j == job => panic!("cancelled"),
                _ => {}
            }
        }
    }

    fn finished(&self, path: &Path, instance: u64) -> (JobId, std::sync::Arc<RunReport>, Vec<String>) {
        match self.run(path, instance) {
            Outcome::Finished(job, report, details) => (job, report, details),
            Outcome::Failed(error, _) => panic!("run failed: {error}"),
        }
    }

    fn loaded(&self, job: JobId) -> bool {
        let ticket = self.engine.ask(job, Query::HeapQl { text: "SELECT class_name FROM class_histogram".into(), page: 0, page_size: 1 });
        loop {
            if let EngineEvent::Answer { ticket: t, answer, .. } = self.events.recv_timeout(Duration::from_secs(60)).expect("answer") {
                if t == ticket {
                    return match answer {
                        Answer::Table(_) => true,
                        Answer::Error(message) if message.contains("no longer loaded") => false,
                        other => panic!("{other:?}"),
                    };
                }
            }
        }
    }
}

#[test]
fn the_least_recently_used_result_makes_room_before_a_refusal() {
    let Some(path) = fixture("web-openj9-sample.hprof") else { return };
    // Plenty, to measure what one loaded result keeps reserved.
    override_memory_limits(limits(1 << 40));
    let cache = tempfile::tempdir().unwrap();
    let (tx, events) = channel();
    // One byte of "physical memory": every index goes to disk, as on a small laptop.
    let config = EngineConfig { cache_dir: cache.path().into(), demo: false, physical_memory_bytes: Some(1), cache_cap_bytes: DEFAULT_CACHE_CAP_BYTES };
    let harness = Harness { engine: Engine::start(config, move |e| drop(tx.send(e))), events, _cache: cache };

    let before = admission_headroom().unwrap();
    let (first, report, _) = harness.finished(&path, 1);
    let held = before - admission_headroom().unwrap();
    let build = report.storage.as_ref().unwrap().estimated_index_bytes;
    assert_eq!(report.storage.as_ref().unwrap().mode, "disk");
    assert!(held > 0 && build > 0, "held {held}, build {build}");
    let (second, _, _) = harness.finished(&path, 2);
    assert_eq!(before - admission_headroom().unwrap(), 2 * held);

    // Room for two loaded results and one more analysis, less eight bytes: the third run fits
    // only once one result is released. The first was asked about last, so the second goes.
    override_memory_limits(limits(2 * held + build.max(held) - 8));
    assert!(harness.loaded(first));
    let (third, _, details) = harness.finished(&path, 3);
    assert!(details.iter().any(|d| d.contains("to make room")), "{details:?}");
    assert!(harness.loaded(first) && harness.loaded(third));
    assert!(!harness.loaded(second), "the least recently used result is released");

    // The class list a stopped analysis leaves behind: every class, shallow sizes only.
    let class_list = |partial: Option<std::sync::Arc<RunReport>>| {
        let partial = partial.expect("a class list is published before the refusal");
        assert!(!partial.retained_ready && partial.suspects.is_empty() && partial.storage.is_none());
        // Row for row what the full analysis counts. The full histogram also has a row for
        // each class object that is itself referenced (no bytes of its own); those need the
        // reference graph and are the only rows missing here.
        let quick: std::collections::HashMap<&str, (u64, u64)> = partial.histogram.iter().map(|c| (c.class_name.as_str(), (c.instances, c.shallow))).collect();
        assert!(quick.len() > 100 && quick.len() <= report.histogram.len());
        for class in &report.histogram {
            match quick.get(class.class_name.as_str()) {
                Some(figures) => assert_eq!(*figures, (class.instances, class.shallow), "{}", class.class_name),
                None => assert!(class.class_name.starts_with("class ") && class.shallow == 0, "{class:?}"),
            }
        }
        let totals = (partial.totals.as_ref().unwrap(), report.totals.as_ref().unwrap());
        assert_eq!((totals.0.instances, totals.0.arrays, totals.0.total_heap_size), (totals.1.instances, totals.1.arrays, totals.1.total_heap_size));
        assert!(partial.histogram.iter().all(|c| c.retained.is_none() && c.instances > 0));
    };
    let listed = "lists every class with its instance count and size";

    // More than this computer could ever grant: nothing is closed for it, and nothing the
    // user could close is suggested.
    override_memory_limits(limits(build.min(held) / 2));
    let Outcome::Failed(error, partial) = harness.run(&path, 4) else { panic!("admitted without room") };
    eprintln!("{error}");
    assert!(error.starts_with("This dump is too large to analyse in full on this computer."), "{error}");
    assert!(!error.contains("Close other programs") && !error.contains("closed") && error.contains(listed), "{error}");
    class_list(partial);
    assert!(harness.loaded(first) && harness.loaded(third), "results stay open when closing them cannot help");

    // Room in memory, none on disk: said before any work is done, with both figures.
    override_memory_limits(limits(1 << 40));
    tenure_engine::disk::override_free_bytes(Some(4096));
    let Outcome::Failed(error, partial) = harness.run(&path, 5) else { panic!("built an index without disk space") };
    eprintln!("{error}");
    assert!(error.starts_with("There is not enough free disk space to analyse this dump: its working files need about"), "{error}");
    assert!(error.contains("0.1 MB is free there") && error.contains(listed), "{error}");
    class_list(partial);
    tenure_engine::disk::override_free_bytes(None);
    assert!(harness.loaded(first) && harness.loaded(third));

    // The computer could hold it, but too little is free at this moment: everything loaded
    // is released, then a refusal that says what would help.
    let ceiling = 2 * held + 2 * build;
    override_memory_limits(Some((ceiling.div_ceil(3) * 4, build / 4)));
    let Outcome::Failed(error, partial) = harness.run(&path, 6) else { panic!("admitted without free memory") };
    eprintln!("{error}");
    assert!(error.starts_with("There is not enough free memory to analyse this dump right now"), "{error}");
    assert!(error.contains("Tenure already closed 2 older results") && error.contains("Close other programs") && error.contains(listed), "{error}");
    assert!(!error.contains("HeapLens") && !error.contains("dump editor"), "{error}");
    class_list(partial);
    assert!(!harness.loaded(first) && !harness.loaded(third));

    // Half of the reservation free is enough for a disk build (it is what one uses).
    override_memory_limits(Some((ceiling.div_ceil(3) * 4, build * 6 / 10)));
    let (seventh, report, _) = harness.finished(&path, 7);
    assert!(report.retained_ready && harness.loaded(seventh));
    override_memory_limits(None);
}
