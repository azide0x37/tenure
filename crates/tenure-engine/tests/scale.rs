//! Scale probes. Ignored by default: they write a large synthetic HPROF, take minutes and
//! print measurements instead of asserting much. Run one at a time:
//!
//! `cargo test --release -p tenure-engine --test scale -- --ignored --nocapture --test-threads=1`
//!
//! `TENURE_SCALE_NODES` sets the size of the synthetic heap (default eight million tree nodes,
//! ten million objects with their arrays).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

#[path = "../../../test-support/fixtures.rs"]
mod fixtures;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hprof_analyzer::indexed::storage::override_memory_limits;
use tenure_core::instance::InstanceId;
use tenure_core::report::RunReport;
use tenure_core::{DumpKind, RunInputs, RunOptions, RunRequest};
use tenure_engine::{Engine, EngineConfig, EngineEvent, DEFAULT_CACHE_CAP_BYTES};

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

struct Harness {
    engine: Engine,
    events: Receiver<EngineEvent>,
    cache: tempfile::TempDir,
    /// The most the cache folder held during the last run: file sizes, and bytes on disk.
    peak: std::cell::Cell<(u64, u64)>,
}

enum Outcome {
    Finished(Arc<RunReport>, Duration, Vec<String>),
    Failed(String, Duration),
}

fn start(physical: Option<u64>) -> Harness {
    let cache = tempfile::tempdir().unwrap();
    let (tx, events) = channel();
    let config = EngineConfig { cache_dir: cache.path().into(), demo: false, physical_memory_bytes: physical, cache_cap_bytes: DEFAULT_CACHE_CAP_BYTES };
    Harness { engine: Engine::start(config, move |e| drop(tx.send(e))), events, cache, peak: Default::default() }
}

impl Harness {
    fn run(&self, path: &Path, instance: u64) -> Outcome {
        let request = RunRequest {
            instance: InstanceId(instance),
            revision: 1,
            inputs: RunInputs { heap: path.to_path_buf(), heap_kind: DumpKind::Hprof, javacore: None, snap: None, core: None },
            options: RunOptions::default(),
        };
        let started = Instant::now();
        let job = self.engine.submit(request);
        let mut stages: Vec<String> = Vec::new();
        self.peak.set((0, 0));
        loop {
            // Between events, look at how much the cache folder holds.
            let event = match self.events.recv_timeout(Duration::from_millis(40)) {
                Ok(event) => event,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    assert!(started.elapsed() < Duration::from_secs(3600), "no result within an hour");
                    let (now, peak) = (self.cache_bytes(), self.peak.get());
                    self.peak.set((peak.0.max(now.0), peak.1.max(now.1)));
                    continue;
                }
                Err(e) => panic!("engine event: {e}"),
            };
            match event {
                EngineEvent::Progress { job: j, progress, .. } if j == job => {
                    let label = progress.stage.label();
                    if stages.last().is_none_or(|last| !last.ends_with(label)) {
                        stages.push(format!("{:>6.1} s  {label}", started.elapsed().as_secs_f64()));
                    }
                }
                EngineEvent::Finished { job: j, report, .. } if j == job => return Outcome::Finished(report, started.elapsed(), stages),
                EngineEvent::Failed { job: j, error, .. } if j == job => return Outcome::Failed(error, started.elapsed()),
                EngineEvent::Cancelled { job: j, .. } if j == job => panic!("cancelled"),
                _ => {}
            }
        }
    }

    /// Bytes below the cache folder: what the files say, and what the disk really holds.
    fn cache_bytes(&self) -> (u64, u64) {
        fn walk(dir: &Path, total: &mut (u64, u64)) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_dir() {
                    walk(&entry.path(), total);
                } else {
                    total.0 += meta.len();
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        total.1 += meta.blocks() * 512;
                    }
                }
            }
        }
        let mut total = (0, 0);
        walk(self.cache.path(), &mut total);
        total
    }

    fn files(&self) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push(path.strip_prefix(root).unwrap_or(&path).display().to_string());
                }
            }
        }
        let mut out = Vec::new();
        walk(self.cache.path(), self.cache.path(), &mut out);
        out.sort();
        out
    }
}

fn describe(name: &str, objects: u64, outcome: &Outcome, harness: &Harness) {
    match outcome {
        Outcome::Finished(report, elapsed, stages) => {
            let storage = report.storage.as_ref().unwrap();
            let (logical, on_disk) = harness.cache_bytes();
            eprintln!(
                "{name}: {objects} objects, {} storage, planned {} MiB ({} bytes an object), {:.1} s, cache {} MiB ({} MiB on disk), at its fullest {} MiB ({} MiB on disk)",
                storage.mode,
                storage.estimated_index_bytes / MIB,
                storage.estimated_index_bytes / objects.max(1),
                elapsed.as_secs_f64(),
                logical / MIB,
                on_disk / MIB,
                harness.peak.get().0 / MIB,
                harness.peak.get().1 / MIB,
            );
            for stage in stages {
                eprintln!("    {stage}");
            }
        }
        Outcome::Failed(error, elapsed) => eprintln!("{name}: refused after {:.1} s: {error}\n    left in the cache: {:?}", elapsed.as_secs_f64(), harness.files()),
    }
}

fn fixture(name: &str) -> Option<PathBuf> {
    let path = fixtures::root().join("browser-test").join(name);
    path.is_file().then_some(path).or_else(|| {
        eprintln!("note: {name} is not present; skipping");
        None
    })
}

/// What the engine's counting pass makes of a dump, printed for comparison with what a run
/// then uses.
fn price(path: &Path) -> hprof_analyzer::indexed::estimate::Estimate {
    let file = std::fs::File::open(path).unwrap();
    let mapping = unsafe { memmap2::Mmap::map(&file) }.unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let buffer = hprof_analyzer::indexed::storage::StorageOptions::default().edge_buffer_bytes;
    let estimate = hprof_analyzer::indexed::estimate::estimate(&mapping, buffer, &cancel, &mut |_| {}).unwrap();
    eprintln!(
        "estimate: memory storage {} MiB; disk index reserves {} MiB and wants {} MiB free, with {} MiB of disk space; {} reference slots",
        estimate.memory_bytes / MIB,
        estimate.disk_bytes / MIB,
        estimate.disk_free_bytes / MIB,
        estimate.index_bytes / MIB,
        estimate.reference_slots,
    );
    estimate
}

/// The free-space check must not promise less disk than a disk build then takes.
fn within_disk_estimate(harness: &Harness, estimate: &hprof_analyzer::indexed::estimate::Estimate) {
    let peak = harness.peak.get();
    assert!(peak.0.max(peak.1) <= estimate.index_bytes, "the cache held {} MiB at its fullest, more than the {} MiB estimated", peak.0.max(peak.1) / MIB, estimate.index_bytes / MIB);
}

fn objects_in(report: &RunReport) -> u64 {
    report.histogram.iter().map(|row| row.instances).sum()
}

/// The largest real dump at hand, with the index in memory and then on disk.
#[test]
#[ignore]
fn ibm8_in_memory_and_on_disk() {
    let Some(path) = fixture("web-ibm8.hprof") else { return };
    let estimate = price(&path);
    for (name, physical) in [("web-ibm8, memory", None), ("web-ibm8, disk", Some(1))] {
        let harness = start(physical);
        let outcome = harness.run(&path, 1);
        let objects = match &outcome {
            Outcome::Finished(report, ..) => objects_in(report),
            Outcome::Failed(..) => 0,
        };
        describe(name, objects, &outcome, &harness);
        if physical.is_some() {
            within_disk_estimate(&harness, &estimate);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// A synthetic heap: a binary tree of `demo/Node` (two references, one array reference, one
// long), every fourth node holding a 16-byte array.

struct Dump {
    out: BufWriter<File>,
    segment: Vec<u8>,
    bytes: u64,
}

impl Dump {
    fn record(&mut self, tag: u8, body: &[u8]) -> std::io::Result<()> {
        self.out.write_all(&[tag])?;
        self.out.write_all(&0u32.to_be_bytes())?;
        self.out.write_all(&(body.len() as u32).to_be_bytes())?;
        self.out.write_all(body)?;
        self.bytes += 9 + body.len() as u64;
        Ok(())
    }

    fn flush_segment(&mut self) -> std::io::Result<()> {
        if self.segment.is_empty() {
            return Ok(());
        }
        let body = std::mem::take(&mut self.segment);
        self.record(0x1c, &body)?;
        self.segment = body;
        self.segment.clear();
        Ok(())
    }
}

const OBJECT: u64 = 0x1000;
const NODE: u64 = 0x2000;

fn node_id(i: u64) -> u64 {
    0x1_0000_0000 + i * 64
}

fn array_id(i: u64) -> u64 {
    0x40_0000_0000 + i * 32
}

/// Returns the number of objects written.
fn write_synthetic(path: &Path, nodes: u64) -> std::io::Result<(u64, u64)> {
    let mut dump = Dump { out: BufWriter::with_capacity(4 << 20, File::create(path)?), segment: Vec::with_capacity(33 << 20), bytes: 31 };
    dump.out.write_all(b"JAVA PROFILE 1.0.2\0")?;
    dump.out.write_all(&8u32.to_be_bytes())?;
    dump.out.write_all(&0u64.to_be_bytes())?;
    for (id, text) in [(1u64, "java/lang/Object"), (2, "demo/Node"), (3, "left"), (4, "right"), (5, "payload"), (6, "value")] {
        let mut body = id.to_be_bytes().to_vec();
        body.extend_from_slice(text.as_bytes());
        dump.record(0x01, &body)?;
    }
    for (serial, class, name) in [(1u32, OBJECT, 1u64), (2, NODE, 2)] {
        let mut body = serial.to_be_bytes().to_vec();
        body.extend_from_slice(&class.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend_from_slice(&name.to_be_bytes());
        dump.record(0x02, &body)?;
    }

    let s = &mut dump.segment;
    for (class, parent, size, fields) in [(OBJECT, 0u64, 0u32, &[][..]), (NODE, OBJECT, 32, &[(3u64, 2u8), (4, 2), (5, 2), (6, 11)][..])] {
        s.push(0x20);
        s.extend_from_slice(&class.to_be_bytes());
        s.extend_from_slice(&0u32.to_be_bytes());
        s.extend_from_slice(&parent.to_be_bytes());
        s.extend_from_slice(&[0u8; 40]); // loader, signers, protection domain, two reserved
        s.extend_from_slice(&size.to_be_bytes());
        s.extend_from_slice(&0u16.to_be_bytes()); // constant pool
        s.extend_from_slice(&0u16.to_be_bytes()); // statics
        s.extend_from_slice(&(fields.len() as u16).to_be_bytes());
        for (name, kind) in fields {
            s.extend_from_slice(&name.to_be_bytes());
            s.push(*kind);
        }
    }
    s.push(0xff); // ROOT_UNKNOWN
    s.extend_from_slice(&node_id(0).to_be_bytes());

    let mut objects = 0u64;
    for i in 0..nodes {
        let child = |n: u64| if n < nodes { node_id(n) } else { 0 };
        let holds_array = i % 4 == 0;
        let s = &mut dump.segment;
        s.push(0x21);
        s.extend_from_slice(&node_id(i).to_be_bytes());
        s.extend_from_slice(&0u32.to_be_bytes());
        s.extend_from_slice(&NODE.to_be_bytes());
        s.extend_from_slice(&32u32.to_be_bytes());
        s.extend_from_slice(&child(2 * i + 1).to_be_bytes());
        s.extend_from_slice(&child(2 * i + 2).to_be_bytes());
        s.extend_from_slice(&(if holds_array { array_id(i) } else { 0 }).to_be_bytes());
        s.extend_from_slice(&i.to_be_bytes());
        objects += 1;
        if holds_array {
            s.push(0x23);
            s.extend_from_slice(&array_id(i).to_be_bytes());
            s.extend_from_slice(&0u32.to_be_bytes());
            s.extend_from_slice(&16u32.to_be_bytes());
            s.push(8); // byte
            s.extend_from_slice(&[i as u8; 16]);
            objects += 1;
        }
        if dump.segment.len() >= 32 << 20 {
            dump.flush_segment()?;
        }
    }
    dump.flush_segment()?;
    dump.record(0x2c, &[])?;
    dump.out.flush()?;
    Ok((objects, dump.bytes))
}

/// A heap several times the largest real one, analysed as the machine allows; then the same
/// dump on a machine that is too small for it, to see what the user is told and what is left.
#[test]
#[ignore]
fn synthetic_heap_then_a_machine_too_small_for_it() {
    let nodes: u64 = std::env::var("TENURE_SCALE_NODES").ok().and_then(|v| v.parse().ok()).unwrap_or(8_000_000);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.hprof");
    let started = Instant::now();
    let (objects, bytes) = write_synthetic(&path, nodes).unwrap();
    eprintln!("synthetic: {objects} objects, {} MiB, written in {:.1} s", bytes / MIB, started.elapsed().as_secs_f64());

    // `TENURE_SCALE_PRETEND_GIB=16,12` measures the run itself on a machine that is busy now:
    // admission is told there are 16 GiB of which 12 are free.
    let pretend = std::env::var("TENURE_SCALE_PRETEND_GIB").ok().and_then(|v| {
        let (total, available) = v.split_once(',')?;
        Some((total.trim().parse::<u64>().ok()? * GIB, available.trim().parse::<u64>().ok()? * GIB))
    });
    override_memory_limits(pretend);
    let estimate = price(&path);
    let only = std::env::var("TENURE_SCALE_ONLY").unwrap_or_default();
    if only != "disk" {
        let harness = start(None);
        let outcome = harness.run(&path, 1);
        if let Outcome::Finished(report, ..) = &outcome {
            assert_eq!(objects_in(report), objects);
        }
        describe("synthetic, as this machine allows", objects, &outcome, &harness);
    }
    if only != "memory" {
        let harness = start(Some(1));
        let outcome = harness.run(&path, 2);
        describe("synthetic, disk index", objects, &outcome, &harness);
        assert!(matches!(outcome, Outcome::Finished(..)), "a disk build is not refused for want of memory that is merely busy");
        within_disk_estimate(&harness, &estimate);
    }

    // A machine with a quarter of the memory the disk build reserves: the dump can never be
    // analysed in full there, whatever is closed. It says so and leaves no files behind.
    let small = (estimate.disk_bytes / 4).max(64 * MIB);
    override_memory_limits(Some((small, small)));
    let harness = start(Some(small));
    let outcome = harness.run(&path, 3);
    describe(&format!("synthetic, on a machine with {} MiB", small / MIB), objects, &outcome, &harness);
    let Outcome::Failed(error, _) = &outcome else { panic!("analysed on a machine too small for it") };
    assert!(error.starts_with("This dump is too large to analyse in full on this computer.") && error.contains("The Histogram still lists every class"), "{error}");
    assert!(harness.files().iter().all(|f| f.starts_with("resources")), "{:?}", harness.files());
    override_memory_limits(None);
}
