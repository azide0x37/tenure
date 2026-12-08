//! The real pipeline (not the demo) on the workbench's HPROF exports.
//!
//! The checkout carries the small reference captures. Explicit IBM and companion tests use the external corpus.
//! Expected counts come from the independent HPROF validator in `tenure-capture` and from
//! `work/heaplens-results.json` (HeapLens' own server run on the OpenJ9 sample).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[path = "../../../test-support/golden.rs"]
mod golden;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tenure_capture::validate::validate_hprof;
use tenure_capture::{convert, ConvertRequest, Input, Observer};
use tenure_core::instance::InstanceId;
use tenure_core::report::{ObjectRow, RunReport};
use tenure_core::{DumpKind, JobId, RunInputs, RunOptions, RunRequest, Stage};
use tenure_engine::{Answer, Engine, EngineConfig, EngineEvent, Query, DEFAULT_CACHE_CAP_BYTES};

fn fixture(name: &str) -> PathBuf {
    golden::required(&format!("browser-test/{name}"))
}

fn request(path: &Path, instance: u64) -> RunRequest {
    RunRequest {
        instance: InstanceId(instance),
        revision: 1,
        inputs: RunInputs { heap: path.to_path_buf(), heap_kind: DumpKind::Hprof, javacore: None, snap: None, core: None },
        options: RunOptions::default(),
    }
}

struct Harness {
    engine: Arc<Engine>,
    events: Receiver<EngineEvent>,
    cache: tempfile::TempDir,
    /// The engine's cache folder: `cache`, or another harness's when shared.
    dir: PathBuf,
}

/// Start a real engine. `memory` overrides physical RAM (a tiny value forces the disk index);
/// `on_event` runs on the engine thread before the event is queued, so a test can cancel at an
/// exact point.
fn start(memory: Option<u64>, cap: u64, on_event: impl Fn(&Engine, &EngineEvent) + Send + Sync + 'static) -> Harness {
    let cache = tempfile::tempdir().unwrap();
    start_in(cache, memory, cap, on_event)
}

fn start_in(cache: tempfile::TempDir, memory: Option<u64>, cap: u64, on_event: impl Fn(&Engine, &EngineEvent) + Send + Sync + 'static) -> Harness {
    let dir = cache.path().to_path_buf();
    start_at(cache, dir, memory, cap, on_event)
}

/// An engine whose cache folder is `dir` (`cache` only lives as long as the harness).
fn start_at(cache: tempfile::TempDir, dir: PathBuf, memory: Option<u64>, cap: u64, on_event: impl Fn(&Engine, &EngineEvent) + Send + Sync + 'static) -> Harness {
    let (tx, events) = channel();
    let slot: Arc<OnceLock<Arc<Engine>>> = Arc::new(OnceLock::new());
    let config = EngineConfig { cache_dir: dir.clone(), demo: false, physical_memory_bytes: memory, cache_cap_bytes: cap };
    let engine = {
        let slot = slot.clone();
        Arc::new(Engine::start(config, move |event| {
            if let Some(engine) = slot.get() {
                on_event(engine, &event);
            }
            let _ = tx.send(event);
        }))
    };
    let _ = slot.set(engine.clone());
    Harness { engine, events, cache, dir }
}

#[derive(Default)]
struct Finished {
    job: Option<JobId>,
    report: Option<Arc<RunReport>>,
    partials: Vec<Arc<RunReport>>,
    stages: Vec<Stage>,
    cancelled: bool,
    failed: Option<String>,
    elapsed: Duration,
}

impl Harness {
    fn run(&self, path: &Path, instance: u64) -> Finished {
        self.run_request(request(path, instance))
    }

    fn run_request(&self, request: RunRequest) -> Finished {
        let started = Instant::now();
        let job = self.engine.submit(request);
        let mut out = Finished { job: Some(job), ..Default::default() };
        loop {
            match self.events.recv_timeout(Duration::from_secs(600)).expect("engine event") {
                EngineEvent::Progress { progress, job: j, .. } if j == job => {
                    if out.stages.last() != Some(&progress.stage) {
                        out.stages.push(progress.stage);
                    }
                }
                EngineEvent::Partial { report, job: j, .. } if j == job => out.partials.push(report),
                EngineEvent::Finished { report, job: j, .. } if j == job => {
                    out.report = Some(report);
                    break;
                }
                EngineEvent::Failed { error, job: j, .. } if j == job => {
                    out.failed = Some(error);
                    break;
                }
                EngineEvent::Cancelled { job: j, .. } if j == job => {
                    out.cancelled = true;
                    break;
                }
                _ => {}
            }
        }
        out.elapsed = started.elapsed();
        out
    }

    fn ask(&self, job: JobId, query: Query) -> Answer {
        let ticket = self.engine.ask(job, query);
        loop {
            if let EngineEvent::Answer { ticket: t, answer, .. } = self.events.recv_timeout(Duration::from_secs(120)).expect("answer") {
                if t == ticket {
                    return answer;
                }
            }
        }
    }

    /// The result is loaded and answers (a one-row HeapQL page; works for any heap).
    fn answers(&self, job: JobId) -> bool {
        let query = Query::HeapQl { text: "SELECT class_name FROM class_histogram".into(), page: 0, page_size: 1 };
        matches!(self.ask(job, query), Answer::Table(table) if table.total_rows > 0)
    }

    fn objects(&self, job: JobId, query: Query) -> Vec<ObjectRow> {
        match self.ask(job, query.clone()) {
            Answer::Objects(rows) => rows,
            other => panic!("{query:?} gave {other:?}"),
        }
    }

    /// Run directories currently in the cache.
    fn run_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .unwrap()
            .flatten()
            .filter(|e| tenure_engine::cache::is_run_dir_name(&e.file_name().to_string_lossy()))
            .map(|e| e.path())
            .collect();
        dirs.sort();
        dirs
    }
}

fn finished(out: &Finished) -> Arc<RunReport> {
    if let Some(error) = &out.failed {
        panic!("run failed: {error}");
    }
    assert!(!out.cancelled, "run was cancelled");
    out.report.clone().expect("report")
}

/// The validator's counts, read independently of the analyzer.
fn validator_counts(path: &Path) -> tenure_core::report::Validation {
    validate_hprof(&Input::open(path).unwrap(), None, &mut |_| Ok(())).unwrap()
}

/// Synthetic class anchors a PHD conversion wrote into this HPROF (each a class plus its one
/// root, named `phd2hprof/SyntheticClassRoots`, `...$1`, ...). Counted from the bytes.
fn anchors_in(path: &Path) -> u64 {
    let bytes = std::fs::read(path).unwrap();
    let needle = b"phd2hprof/SyntheticClassRoots";
    bytes.windows(needle.len()).filter(|w| w == needle).count() as u64
}

fn is_anchor_name(name: &str) -> bool {
    name.contains("SyntheticClassRoots")
}

fn check_against_validator(name: &str, report: &RunReport) {
    let path = fixture(name);
    let v = validator_counts(&path);
    let totals = report.totals.as_ref().unwrap();
    eprintln!(
        "{name}: analyzer classes {} instances {} arrays {} roots {} heap {} reachable {:?}; validator classes {} instances {} arrays {}+{} roots {}",
        totals.classes, totals.instances, totals.arrays, totals.gc_roots, totals.total_heap_size, totals.reachable_heap_size, v.classes, v.instances, v.object_arrays, v.primitive_arrays, v.roots
    );
    // The conversion's synthetic anchors are left out of the counts.
    let anchors = anchors_in(&path);
    assert_eq!(totals.instances, v.instances, "{name} instances");
    assert_eq!(totals.arrays, v.object_arrays + v.primitive_arrays, "{name} arrays");
    assert_eq!(totals.classes, v.classes - anchors, "{name} classes");
    assert_eq!(totals.gc_roots, v.roots - anchors, "{name} GC roots");
    assert!(report.histogram.iter().all(|r| !is_anchor_name(&r.class_name)), "{name}: anchor in the histogram");
    assert!(report.suspects.iter().all(|s| !is_anchor_name(&s.class_name)), "{name}: anchor among the suspects");
}

fn check_report_shape(name: &str, out: &Finished, report: &RunReport) {
    // Stages in order, each analysis stage reported.
    for stage in [Stage::Index, Stage::Edges, Stage::Dominators, Stage::Insights] {
        assert!(out.stages.contains(&stage), "{name}: no {stage:?} progress in {:?}", out.stages);
    }
    let mut sorted = out.stages.clone();
    sorted.sort();
    assert_eq!(sorted, out.stages, "{name}: stages out of order");

    // The shallow partial: totals and histogram, no retained sizes yet.
    let shallow = out.partials.iter().find(|p| p.totals.is_some()).unwrap_or_else(|| panic!("{name}: no shallow partial"));
    assert!(!shallow.retained_ready && !shallow.histogram.is_empty());
    assert!(shallow.histogram.iter().all(|row| row.retained.is_none()));
    assert!(shallow.totals.as_ref().unwrap().reachable_heap_size.is_none());
    assert_eq!(shallow.totals.as_ref().unwrap().instances, report.totals.as_ref().unwrap().instances);

    // The final report.
    assert!(report.retained_ready);
    assert!(report.histogram.iter().all(|row| row.retained.is_some()));
    assert!(report.histogram.windows(2).all(|w| w[0].retained >= w[1].retained), "{name}: histogram not sorted by retained size");
    let totals = report.totals.as_ref().unwrap();
    assert!(totals.reachable_heap_size.unwrap() <= totals.total_heap_size);
    assert!(report.waste.is_some());
    let storage = report.storage.as_ref().unwrap();
    assert!(storage.estimated_index_bytes > 0 && storage.physical_memory_bytes > 0);
    assert!(report.hprof.is_some());
}

#[test]
fn fixtures_match_the_validator_and_recorded_heaplens_results() {
    let harness = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    for (n, name) in ["web-openj9-sample.hprof", "web-large-v5.hprof", "web-legacy.hprof"].into_iter().enumerate() {
        let path = fixture(name);
        let out = harness.run(&path, n as u64 + 1);
        let report = finished(&out);
        eprintln!("{name}: {} ms, storage {:?}", out.elapsed.as_millis(), report.storage);
        check_report_shape(name, &out, &report);
        check_against_validator(name, &report);
        assert_eq!(report.storage.as_ref().unwrap().mode, "memory", "{name} is small enough for memory storage");
    }

    // HeapLens' own server run on the OpenJ9 sample, recorded by the workbench.
    let path = fixture("web-openj9-sample.hprof");
    let text = std::fs::read_to_string(golden::required("heaplens-results.json")).unwrap();
    let recorded: serde_json::Value = serde_json::from_str(&text).unwrap();
    let summary = &recorded["analysis"]["summary"];
    let out = harness.run(&path, 10);
    let report = finished(&out);
    let totals = report.totals.as_ref().unwrap();
    // HeapLens counts the one synthetic anchor (a class with no shallow size, and its root).
    assert_eq!(anchors_in(&path), 1);
    assert_eq!(totals.classes, summary["total_classes"].as_u64().unwrap() - 1);
    assert_eq!(totals.instances, summary["total_instances"].as_u64().unwrap());
    assert_eq!(totals.arrays, summary["total_arrays"].as_u64().unwrap());
    assert_eq!(totals.gc_roots, summary["total_gc_roots"].as_u64().unwrap() - 1);
    assert_eq!(totals.total_heap_size, summary["total_heap_size"].as_u64().unwrap());
    assert_eq!(totals.reachable_heap_size, summary["reachable_heap_size"].as_u64());
    let recorded_rows = recorded["analysis"]["class_histogram"].as_array().unwrap();
    assert!(is_anchor_name(recorded_rows[0]["class_name"].as_str().unwrap()), "HeapLens put the anchor first");
    let top = recorded_rows.iter().find(|r| !is_anchor_name(r["class_name"].as_str().unwrap())).unwrap();
    assert_eq!(report.histogram[0].class_name, top["class_name"].as_str().unwrap());
    assert_eq!(report.histogram[0].retained, top["retained_size"].as_u64());
}

#[test]
#[ignore = "requires the external workbench capture with companions"]
fn companion_capture_matches_the_validator() {
    let name = "web-capture.hprof";
    let harness = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let out = harness.run(&fixture(name), 1);
    let report = finished(&out);
    check_report_shape(name, &out, &report);
    check_against_validator(name, &report);
    assert_eq!(report.storage.as_ref().unwrap().mode, "memory");
}

#[test]
fn every_query_is_answered_on_the_openj9_sample() {
    let path = fixture("web-openj9-sample.hprof");
    let harness = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let out = harness.run(&path, 1);
    let report = finished(&out);
    let job = out.job.unwrap();

    // Dominator tree: top level, then one level down.
    let top = harness.objects(job, Query::Dominated { object: None });
    assert!(!top.is_empty());
    assert!(top.windows(2).all(|w| w[0].retained >= w[1].retained));
    let parent = top.iter().find(|r| r.has_children).expect("a top-level node with children");
    let children = harness.objects(job, Query::Dominated { object: Some(parent.id) });
    assert!(!children.is_empty() && children.iter().all(|c| c.retained <= parent.retained));

    // The workbench's marker objects (heaplens-results.json: payload_referrers, payload_path).
    let (payload, markers, marker_array) = (4726409792u64, [4726410400u64, 4726410440], 4726410856u64);
    let referrers: HashSet<u64> = harness.objects(job, Query::Referrers { object: payload }).iter().map(|r| r.id).collect();
    assert_eq!(referrers, markers.into_iter().collect());
    let path_rows = harness.objects(job, Query::RootPath { object: payload });
    assert_eq!(path_rows.last().unwrap().id, payload);
    assert!(path_rows.iter().all(|r| r.node_type != "SuperRoot"));
    let ids: Vec<u64> = path_rows.iter().map(|r| r.id).collect();
    // HeapLens' path starts at the synthetic anchor (0x1); Tenure's at the class it holds.
    assert_eq!(ids, vec![4660157000, marker_array, markers[0], payload]);

    // Inspect an instance: two references, as HeapLens reported. HeapLens shows the converter's
    // slot names (phdRef0, phdRef1); Tenure numbers them, as a heap dump has no field names.
    match harness.ask(job, Query::Inspect { object: markers[0] }) {
        Answer::Detail(detail) => {
            assert_eq!(detail.row.class_name, "HeapFixture$Marker");
            let refs: Vec<(String, Option<u64>)> = detail.fields.iter().map(|f| (f.name.clone(), f.reference)).collect();
            assert_eq!(refs, vec![("#1".to_string(), Some(4726410440)), ("#2".to_string(), Some(payload))]);
            assert_eq!(detail.core_fields_read, None);
            assert_eq!(detail.fields[1].type_name, "HeapFixture$Payload");
        }
        other => panic!("{other:?}"),
    }
    // Inspect an object array: its elements.
    match harness.ask(job, Query::Inspect { object: marker_array }) {
        Answer::Detail(detail) => {
            let elements: HashSet<u64> = detail.fields.iter().filter_map(|f| f.reference).collect();
            assert!(markers.iter().all(|m| elements.contains(m)), "{:?}", detail.fields);
        }
        other => panic!("{other:?}"),
    }
    // Inspect a String: decoded text when the PHD carried it, never a failure.
    let string = harness.objects(job, Query::Instances { class_name: "java.lang.String".into(), limit: 3 });
    assert_eq!(string.len(), 3);
    assert!(string.windows(2).all(|w| w[0].retained >= w[1].retained));
    match harness.ask(job, Query::Inspect { object: string[0].id }) {
        Answer::Detail(detail) => eprintln!("String 0x{:x} text: {:?}", string[0].id, detail.text),
        other => panic!("{other:?}"),
    }

    // Instances by class, in the histogram's own spelling and in the internal one.
    let busiest = report.histogram.iter().find(|r| r.instances > 10 && !r.class_name.starts_with("class ")).unwrap();
    let rows = harness.objects(job, Query::Instances { class_name: busiest.class_name.clone(), limit: 7 });
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().all(|r| r.class_name == busiest.class_name));
    let slashed = busiest.class_name.replace('.', "/");
    assert_eq!(harness.objects(job, Query::Instances { class_name: slashed, limit: 7 }).len(), 7);

    // HeapQL, paged from 0.
    let sql = "SELECT class_name, instance_count, retained_size FROM class_histogram ORDER BY retained_size DESC";
    let (first, second) = match (
        harness.ask(job, Query::HeapQl { text: sql.into(), page: 0, page_size: 5 }),
        harness.ask(job, Query::HeapQl { text: sql.into(), page: 1, page_size: 5 }),
    ) {
        (Answer::Table(a), Answer::Table(b)) => (a, b),
        other => panic!("{other:?}"),
    };
    assert_eq!(first.columns, vec!["class_name", "instance_count", "retained_size"]);
    assert_eq!(first.rows.len(), 5);
    // HeapQL queries the analyzer's own tables, which still hold the synthetic anchor.
    assert_eq!(first.total_rows, report.histogram.len() as u64 + anchors_in(&path));
    let first_real = first.rows.iter().find(|row| !is_anchor_name(&row[0])).unwrap();
    assert_eq!(first_real[0], report.histogram[0].class_name);
    assert_ne!(first.rows[0], second.rows[0]);

    // Readable errors, not panics.
    for query in [Query::Inspect { object: 0xdead_beef }, Query::Referrers { object: 0xdead_beef }, Query::RootPath { object: 0xdead_beef }, Query::Dominated { object: Some(0xdead_beef) }, Query::HeapQl { text: "SELEKT nothing".into(), page: 0, page_size: 10 }] {
        match harness.ask(job, query.clone()) {
            Answer::Error(message) => assert!(!message.is_empty(), "{query:?}"),
            other => panic!("{query:?} gave {other:?}"),
        }
    }
    assert_eq!(harness.objects(job, Query::Instances { class_name: "no.such.Class".into(), limit: 5 }), vec![]);
}

#[test]
fn largest_drop_opens_the_same_subtree_in_memory_and_on_disk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/thumbnail-cache.phd");
    let search = |memory, mode| {
        let harness = start(memory, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
        let mut req = request(&path, 1);
        req.inputs.heap_kind = DumpKind::Phd;
        let run = harness.run_request(req);
        assert_eq!(finished(&run).storage.as_ref().unwrap().mode, mode);
        let job = run.job.unwrap();
        let Answer::RetainedDrop(Some(drop)) = harness.ask(job, Query::LargestDrop { object: None }) else {
            panic!("expected a drop in the thumbnail cache");
        };
        assert!(drop.parent.has_children && !is_anchor_name(&drop.parent.class_name));
        assert!(drop.parent.retained > drop.largest_child_bytes);
        let children = harness.objects(job, Query::Dominated { object: Some(drop.parent.id) });
        assert_eq!(children.len(), drop.child_count);
        assert_eq!(children[0].retained, drop.largest_child_bytes);
        assert_eq!(harness.ask(job, Query::LargestDrop { object: Some(drop.parent.id) }), Answer::RetainedDrop(Some(drop.clone())));
        drop
    };
    assert_eq!(search(None, "memory"), search(Some(1 << 20), "disk"));
}

#[test]
fn a_forced_disk_run_matches_memory_and_survives_pruning_while_loaded() {
    let path = fixture("web-large-v5.hprof");
    let memory = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let in_memory = finished(&memory.run(&path, 1));

    // 1 MiB of "physical memory" sends every index to disk; a zero cap prunes after each run.
    let disk = start(Some(1 << 20), 0, |_, _| {});
    let out = disk.run(&path, 1);
    let on_disk = finished(&out);
    let storage = on_disk.storage.as_ref().unwrap();
    assert_eq!(storage.mode, "disk");
    assert_eq!(storage.physical_memory_bytes, 1 << 20);
    assert_eq!(on_disk.totals, in_memory.totals);
    assert_eq!(on_disk.histogram, in_memory.histogram);
    assert_eq!(on_disk.suspects, in_memory.suspects);
    assert_eq!(on_disk.waste, in_memory.waste);
    check_report_shape("web-large-v5 (disk)", &out, &on_disk);

    // The index is on disk, in the run's directory, and the loaded run is not pruned.
    let job = out.job.unwrap();
    let dirs = disk.run_dirs();
    assert_eq!(dirs.len(), 1);
    assert!(std::fs::read_dir(dirs[0].join("index")).unwrap().count() > 0);
    let top = disk.objects(job, Query::Dominated { object: None });
    assert_eq!(top, memory.objects(JobId(1), Query::Dominated { object: None }));

    // Once forgotten, the next run's prune removes it.
    disk.engine.forget(job);
    let second = disk.run(&path, 2);
    finished(&second);
    assert_eq!(disk.run_dirs(), vec![disk.cache.path().join(format!("i2-r1-j{}", second.job.unwrap().0))]);
}

#[test]
fn cancelling_mid_run_stops_promptly_and_leaves_no_index() {
    let path = fixture("web-large-v5.hprof");
    // Cancel from inside the engine the moment the shallow histogram is published: phase 2 and
    // the dominator tree are still ahead, and a disk index is half built.
    let cancelled_at = Arc::new(OnceLock::<Instant>::new());
    let mark = cancelled_at.clone();
    let harness = start(Some(1 << 20), DEFAULT_CACHE_CAP_BYTES, move |engine, event| {
        if let EngineEvent::Partial { job, report, .. } = event {
            if report.totals.is_some() && mark.set(Instant::now()).is_ok() {
                engine.cancel(*job);
            }
        }
    });
    let out = harness.run(&path, 1);
    assert!(out.cancelled, "run was not cancelled (failed: {:?})", out.failed);
    let stopped_after = cancelled_at.get().expect("shallow partial seen").elapsed();
    assert!(stopped_after < Duration::from_secs(2), "took {stopped_after:?} to stop");
    assert!(!out.stages.contains(&Stage::Dominators), "{:?}", out.stages);
    assert!(harness.run_dirs().is_empty(), "left behind: {:?}", harness.run_dirs());
    match harness.ask(out.job.unwrap(), Query::Dominated { object: None }) {
        Answer::Error(_) => {}
        other => panic!("{other:?}"),
    }

    // Cancelling before the run starts is reported too.
    let harness = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let job = harness.engine.submit(request(&path, 3));
    harness.engine.cancel(job);
    loop {
        match harness.events.recv_timeout(Duration::from_secs(60)).unwrap() {
            EngineEvent::Cancelled { job: j, .. } if j == job => break,
            EngineEvent::Finished { job: j, .. } if j == job => panic!("finished despite cancel"),
            _ => {}
        }
    }
}

#[test]
fn engine_start_prunes_old_runs_to_the_cap() {
    let cache = tempfile::tempdir().unwrap();
    let old = cache.path().join("i9-r1-j9");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("heap.hprof"), vec![1u8; 256 * 1024]).unwrap();
    let keep = cache.path().join("resources");
    std::fs::create_dir_all(&keep).unwrap();
    let _harness = start_in(cache, None, 64 * 1024, |_, _| {});
    assert!(!old.exists());
    assert!(keep.exists());
}

struct Quiet;
impl Observer for Quiet {
    fn progress(&mut self, _: tenure_core::Progress) {}
    fn cancelled(&self) -> bool {
        false
    }
}

/// Without recovered roots the PHD conversion adds a synthetic holder class that keeps every
/// class reachable. It is the conversion's, not the JVM's: no histogram row, suspect,
/// dominator row, count, path step or referrer may show it.
#[test]
fn a_converted_phd_shows_no_synthetic_anchor() {
    let path = golden::required("openj9-sample.phd");
    // What the conversion writes (the HPROF bytes themselves are not Tenure's to change).
    let out = tempfile::tempdir().unwrap();
    let inputs = RunInputs { heap: path.clone(), heap_kind: DumpKind::Phd, javacore: None, snap: None, core: None };
    let conversion = convert(&ConvertRequest { inputs: &inputs, roots: Default::default(), out_dir: out.path(), timestamp_ms: Some(0) }, &mut Quiet).unwrap();
    assert_eq!(conversion.roots.synthetic_anchors, 1);
    assert_eq!(anchors_in(&conversion.hprof), 1);

    let harness = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let out = harness.run_request(RunRequest { instance: InstanceId(1), revision: 1, inputs, options: RunOptions::default() });
    let report = finished(&out);
    let job = out.job.unwrap();
    assert_eq!(report.roots.as_ref().unwrap().synthetic_anchors, 1);

    // Report: counts, histogram, suspects; the shallow partial agrees.
    let totals = report.totals.as_ref().unwrap();
    assert_eq!(totals.classes, conversion.validation.classes - 1);
    assert_eq!(totals.gc_roots, conversion.validation.roots - 1);
    assert_eq!(totals.instances, conversion.validation.instances);
    let shallow = out.partials.iter().find(|p| p.totals.is_some()).unwrap();
    assert_eq!(shallow.totals.as_ref().unwrap().classes, totals.classes);
    assert_eq!(shallow.totals.as_ref().unwrap().gc_roots, totals.gc_roots);
    for rows in [&report.histogram, &shallow.histogram] {
        assert!(!rows.is_empty() && rows.iter().all(|r| !is_anchor_name(&r.class_name)), "{:?}", &rows[..3]);
    }
    assert!(report.histogram.iter().all(|r| r.retained.unwrap() < totals.reachable_heap_size.unwrap() / 2), "nothing retains most of the heap");
    assert!(!report.suspects.is_empty());
    assert!(report.suspects.iter().all(|s| !is_anchor_name(&s.class_name) && s.object_id != Some(1) && s.retained_percent < 50.0), "{:?}", report.suspects);
    // The anchor hid this top-level map (10.5% of the reachable heap) from the suspects.
    let map = 4726027944u64;
    assert!(report.suspects.iter().any(|s| s.object_id == Some(map)), "{:?}", report.suspects);

    // Dominator tree: the anchor's children are the top level.
    let top = harness.objects(job, Query::Dominated { object: None });
    assert!(top.iter().all(|r| !is_anchor_name(&r.class_name) && r.id != 1));
    assert!(top.windows(2).all(|w| w[0].retained >= w[1].retained));
    assert_eq!(top[0].id, map);
    assert!(top.iter().any(|r| r.class_name == "class java.lang.System"));
    assert_eq!(harness.objects(job, Query::Dominated { object: Some(0) }), top);

    // Root paths start at a real object; referrers and inspection never show the anchor.
    for row in top.iter().take(5) {
        let path = harness.objects(job, Query::RootPath { object: row.id });
        assert!(!path.is_empty() && path.iter().all(|r| !is_anchor_name(&r.class_name)), "{path:?}");
        assert_eq!(path.last().unwrap().id, row.id);
    }
    let system = top.iter().find(|r| r.class_name == "class java.lang.System").unwrap().id;
    let referrers = harness.objects(job, Query::Referrers { object: system });
    assert!(!referrers.is_empty() && referrers.iter().all(|r| !is_anchor_name(&r.class_name)));
    for query in [Query::Inspect { object: 1 }, Query::Dominated { object: Some(1) }, Query::LargestDrop { object: Some(1) }, Query::RootPath { object: 1 }, Query::Referrers { object: 1 }] {
        assert!(matches!(harness.ask(job, query.clone()), Answer::Error(_)), "{query:?}");
    }
    assert_eq!(harness.objects(job, Query::Instances { class_name: "phd2hprof.SyntheticClassRoots".into(), limit: 5 }), vec![]);
}

/// Two results stay loaded at once, one in memory and one on disk, and a third analysis runs
/// while both hold their memory reservations. (On Windows the second admission used to fail
/// with "another process has locked a portion of the file".)
#[test]
fn results_stay_loaded_in_memory_and_on_disk_while_more_runs_start() {
    let (small, large) = (fixture("web-openj9-sample.hprof"), fixture("web-large-v5.hprof"));
    let memory = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let disk = start(Some(1), DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let first = memory.run(&small, 1);
    assert_eq!(finished(&first).storage.as_ref().unwrap().mode, "memory");
    let second = disk.run(&large, 2);
    assert_eq!(finished(&second).storage.as_ref().unwrap().mode, "disk");
    let third = memory.run(&large, 3);
    assert_eq!(finished(&third).storage.as_ref().unwrap().mode, "memory");
    let fourth = disk.run(&small, 4);
    assert_eq!(finished(&fourth).storage.as_ref().unwrap().mode, "disk");
    // Every one still answers, and the same dump gives the same tree either way.
    for (harness, out) in [(&memory, &first), (&disk, &second), (&memory, &third), (&disk, &fourth)] {
        assert!(harness.answers(out.job.unwrap()));
    }
    let top = |harness: &Harness, out: &Finished| harness.objects(out.job.unwrap(), Query::Dominated { object: None });
    assert_eq!(top(&memory, &first), top(&disk, &fourth));
    assert!(!top(&memory, &first).is_empty());
}

/// Forget a disk-backed result and analyse the same instance again at once: the old index is
/// released (and pruned), the new one is built beside it, and nothing collides.
#[test]
fn a_forgotten_disk_result_can_be_analysed_again_at_once() {
    let path = fixture("web-large-v5.hprof");
    let harness = start(Some(1), 0, |_, _| {});
    let first = harness.run(&path, 5);
    let report = finished(&first);
    let job = first.job.unwrap();
    let top = harness.objects(job, Query::Dominated { object: None });
    harness.engine.forget(job);
    let mut request = request(&path, 5);
    request.revision = 2;
    let second = harness.run_request(request);
    let again = finished(&second);
    assert_eq!(again.storage.as_ref().unwrap().mode, "disk");
    assert_eq!(again.totals, report.totals);
    assert_eq!(harness.objects(second.job.unwrap(), Query::Dominated { object: None }), top);
    match harness.ask(job, Query::Dominated { object: None }) {
        Answer::Error(message) => assert!(message.contains("no longer loaded"), "{message}"),
        other => panic!("{other:?}"),
    }
    // Only the loaded run's directory is left (cap 0 prunes the rest).
    assert_eq!(harness.run_dirs(), vec![harness.dir.join(format!("i5-r2-j{}", second.job.unwrap().0))]);
}

/// A second engine on the same cache folder (another Tenure process, say) numbers its runs
/// past the first one's and never prunes a run the first one still has loaded.
#[test]
fn a_run_loaded_elsewhere_is_not_pruned() {
    let path = fixture("web-large-v5.hprof");
    let first = start(Some(1), DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let out = first.run(&path, 1);
    finished(&out);
    let job = out.job.unwrap();
    let loaded = first.run_dirs();
    assert_eq!(loaded.len(), 1);

    // Share the first engine's folder; a zero cap prunes everything it may.
    let second = start_at(tempfile::tempdir().unwrap(), first.dir.clone(), Some(1), 0, |_, _| {});
    assert!(loaded[0].join("index").exists(), "the second engine's start pruned a loaded run");
    let other = second.run(&path, 1);
    finished(&other);
    assert!(other.job.unwrap().0 > job.0, "run directories must not collide");
    assert!(loaded[0].join("index").exists(), "a run loaded by another engine was pruned");
    assert!(first.answers(job));
    first.engine.forget(job);
    let third = second.run(&path, 2);
    finished(&third);
    assert!(!loaded[0].exists(), "a released run is pruned");
}

/// The 321 MB IBM Java 8 export. Run with
/// `cargo test --release -p tenure-engine --test analysis -- --ignored --nocapture`.
#[test]
#[ignore = "requires the external IBM Java 8 reference export"]
fn large_ibm8_capture() {
    let path = fixture("web-ibm8.hprof");
    let harness = start(None, DEFAULT_CACHE_CAP_BYTES, |_, _| {});
    let out = harness.run(&path, 1);
    let report = finished(&out);
    check_report_shape("web-ibm8", &out, &report);
    check_against_validator("web-ibm8.hprof", &report);
    let job = out.job.unwrap();
    let top = harness.objects(job, Query::Dominated { object: None });
    let started = Instant::now();
    let _ = harness.objects(job, Query::RootPath { object: top[0].id });
    let instances = harness.objects(job, Query::Instances { class_name: report.histogram[1].class_name.clone(), limit: 50 });
    eprintln!(
        "web-ibm8: analysis {:.2} s, storage {:?}, {} suspects, top class {} ({:?} retained); two queries {} ms ({} instances)",
        out.elapsed.as_secs_f64(),
        report.storage,
        report.suspects.len(),
        report.histogram[0].class_name,
        report.histogram[0].retained,
        started.elapsed().as_millis(),
        instances.len()
    );
}

/// Both intake routes use the same pipeline. Replace the producer file after
/// the shallow pass, then finish retained analysis on the captured version.
#[test]
fn snapshot_survives_a_producer_rewrite() {
    use tenure_core::Arrival;
    for arrival in [Arrival::Existing, Arrival::Arrived { batch: 1, at: 0 }] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.hprof");
        std::fs::copy(fixture("web-legacy.hprof"), &path).unwrap();
        let identity = tenure_capture::probe::probe(&path, arrival).unwrap().unwrap();
        assert_eq!(identity.kind, DumpKind::Hprof);
        let source = path.clone();
        let harness = start(None, DEFAULT_CACHE_CAP_BYTES, move |_, event| {
            if matches!(event, EngineEvent::Partial { report, .. } if !report.histogram.is_empty()) {
                std::fs::write(&source, b"new transfer").unwrap();
            }
        });
        let report = finished(&harness.run(&path, 1));
        assert!(report.retained_ready && !report.histogram.is_empty());
        assert_eq!(std::fs::read(path).unwrap(), b"new transfer");
    }
}
