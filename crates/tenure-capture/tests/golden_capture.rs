//! The fidelity gate with companions: a PHD with its javacore, Snap trace and system core must
//! convert to the workbench's own exports byte for byte.
//!
//! `work/browser-test/check.cjs` loaded each set into the workbench and exported it with the
//! default root choice (synthetic anchors) and the "same event" box unticked:
//!
//! - `web-capture.hprof`: `capture/` — PHD, javacore and Snap (OpenJDK 21 on macOS: threads and
//!   loaders join, no core).
//! - `web-ibm8.hprof`: `ibm8/` — PHD, javacore, Snap and the 914 MB ELF core of IBM Java 8 on
//!   Linux (every recovery path: VM threads, JNI globals, permanent classes, statics, named
//!   instance fields, core array contents and the fallback CSV).
//!
//! The header timestamp was the PHD's last-modified time; it is read back from the golden.
//! Missing fixtures skip with a note. The ibm8 comparison is `#[ignore]`d for time and disk:
//!
//!     cargo test --release -p tenure-capture --test golden_capture -- --ignored --nocapture

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tenure_capture::convert::Silent;
use tenure_capture::{convert, ConvertRequest, Input};
use tenure_core::report::Tone;
use tenure_core::run::Companion;
use tenure_core::{DumpKind, RootMode, RunInputs};

#[path = "../../../test-support/fixtures.rs"]
mod fixtures;

fn fixture(rel: &str) -> Option<PathBuf> {
    let path = fixtures::root().join(rel);
    if path.exists() {
        Some(path)
    } else {
        eprintln!("skipped: fixture {} is not present", path.display());
        None
    }
}

/// The one file in `dir` ending with `suffix` (`file()` in check.cjs).
fn member(dir: &str, suffix: &str) -> Option<PathBuf> {
    let dir = fixture(dir)?;
    let found = fs::read_dir(&dir).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(suffix))
    });
    if found.is_none() {
        eprintln!("skipped: no *{suffix} in {}", dir.display());
    }
    found
}

fn companion(path: &Path, tolerance_secs: i64, stated: bool) -> Option<Companion> {
    Some(Companion { path: path.to_path_buf(), stated, tolerance_secs })
}

fn golden_timestamp(golden: &[u8]) -> i64 {
    i64::from_be_bytes(golden[23..31].try_into().unwrap())
}

/// First differing offset of two files, compared through their mappings.
fn first_difference(a: &Path, b: &Path) -> Option<u64> {
    let (a, b) = (Input::open(a).unwrap(), Input::open(b).unwrap());
    let (x, y) = (a.bytes(), b.bytes());
    let n = x.len().min(y.len());
    let mut at = 0;
    while at < n {
        let end = (at + (1 << 20)).min(n);
        if x[at..end] != y[at..end] {
            return Some((at + x[at..end].iter().zip(&y[at..end]).position(|(p, q)| p != q).unwrap()) as u64);
        }
        at = end;
    }
    (x.len() != y.len()).then_some(n as u64)
}

/// Where in the HPROF `at` falls: the record or heap subrecord tag around it, for the report.
fn describe(path: &Path, at: u64) -> String {
    let input = Input::open(path).unwrap();
    let b = input.bytes();
    let w = u32::from_be_bytes(b[19..23].try_into().unwrap()) as u64;
    let mut p = 31u64;
    while p + 9 <= b.len() as u64 {
        let tag = b[p as usize];
        let len = u32::from_be_bytes(b[p as usize + 5..p as usize + 9].try_into().unwrap()) as u64;
        let end = p + 9 + len;
        if at < end {
            if tag == 0x1c && at >= p + 9 {
                // Walk the segment's subrecords far enough to name the one holding `at`.
                return format!("heap dump segment at {p}, {} bytes into it", at - p - 9);
            }
            return format!("record tag 0x{tag:02x} at {p}, length {len}, w={w}");
        }
        p = end;
    }
    "past the last record".to_string()
}

fn check(inputs: RunInputs, golden: &Path) -> tenure_capture::Conversion {
    check_with_csv(inputs, golden).0
}

/// [`check`], also returning the fallback CSV's bytes when one was written.
fn check_with_csv(inputs: RunInputs, golden: &Path) -> (tenure_capture::Conversion, Option<Vec<u8>>) {
    let expected = Input::open(golden).unwrap();
    let out = tempfile::tempdir().unwrap();
    let request = ConvertRequest {
        inputs: &inputs,
        roots: RootMode::SyntheticAnchors,
        out_dir: out.path(),
        timestamp_ms: Some(golden_timestamp(expected.bytes())),
    };
    let started = Instant::now();
    let conversion = convert(&request, &mut Silent).unwrap();
    let elapsed = started.elapsed().as_secs_f64();
    let diff = first_difference(&conversion.hprof, golden);
    let described = diff.map(|at| describe(golden, at));
    let length = fs::metadata(&conversion.hprof).unwrap().len();
    let csv = conversion.coverage.as_ref().and_then(|c| c.fallback_csv.as_ref()).map(|p| fs::read(p).unwrap());
    // The output can be hundreds of MB: gone before any assertion can fail.
    drop(out);
    if let Some(at) = diff {
        panic!(
            "{} differs from {} at byte {at} ({}); lengths {length} and {}",
            conversion.source.name,
            golden.display(),
            described.unwrap(),
            expected.len()
        );
    }
    assert_eq!(conversion.validation.bytes, expected.len());
    assert_eq!(conversion.validation.missing_roots, 0);
    eprintln!(
        "{}: {} bytes, identical to {}, {elapsed:.2} s",
        conversion.source.name,
        length,
        golden.file_name().unwrap().to_string_lossy()
    );
    (conversion, csv)
}

fn capture_inputs() -> Option<(RunInputs, PathBuf)> {
    let phd = member("browser-test/capture", ".phd")?;
    let java = member("browser-test/capture", ".txt")?;
    let snap = member("browser-test/capture", ".trc")?;
    let golden = fixture("browser-test/web-capture.hprof")?;
    let inputs = RunInputs {
        heap: phd,
        heap_kind: DumpKind::Phd,
        javacore: companion(&java, 0, false),
        snap: companion(&snap, 0, false),
        core: None,
    };
    Some((inputs, golden))
}

#[test]
fn capture_matches_workbench() {
    let Some((inputs, golden)) = capture_inputs() else { return };
    let c = check(inputs, &golden);
    // The numbers the workbench logged for this set (final-chrome.log).
    assert_eq!(c.roots.thread_roots, 24);
    assert_eq!(c.roots.stack_frames, 16);
    assert_eq!(c.roots.omitted_frames, 0);
    let titles: Vec<_> = c.evidence.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Javacore", "Snap trace"]);
    assert_eq!(
        c.evidence[0].detail,
        "Capture filenames agree on PID and time. 24 thread records. 24 type-checked thread roots, 16 stack frames and 3 class loader links in HPROF."
    );
    assert_eq!(
        c.evidence[1].detail,
        "Capture filenames agree on PID and time. 25 trace buffers, 25 trace thread IDs, 24 also present in the javacore. Trace context is shown below."
    );
    assert!(c.evidence.iter().all(|e| e.tone == Tone::Good));
    assert!(c.coverage.is_none());
    let jc = c.javacore.unwrap();
    assert_eq!(jc.threads.len(), 24);
    let worker = jc.threads.iter().find(|t| t.name == "offline-fixture-worker").unwrap();
    assert!(worker.joined && worker.snap_name.is_some());
    assert_eq!(c.snap.unwrap().threads.len(), 25);
}

/// check.cjs: the gzipped PHD with the javacore joins the same threads, and (the Snap being
/// context only) writes the same bytes.
#[test]
fn gzipped_capture_matches_workbench() {
    let Some((mut inputs, golden)) = capture_inputs() else { return };
    let Some(gz) = fixture("browser-test/heapdump.20261204.101333.82225.0001.phd.gz") else { return };
    inputs.heap = gz;
    inputs.snap = None;
    let c = check(inputs, &golden);
    assert_eq!(c.roots.thread_roots, 24);
    assert_eq!(c.evidence[0].title, "Capture containers");
    assert_eq!(c.evidence[0].detail, "heapdump.20261204.101333.82225.0001.phd.gz · gzip");
}

/// check.cjs: a renamed PHD loses its filename identity, so the javacore joins only when the
/// operator confirms the pair; confirmed, the export is the same.
#[test]
fn renamed_capture_joins_only_when_confirmed() {
    let Some((mut inputs, golden)) = capture_inputs() else { return };
    let Some(renamed) = fixture("browser-test/renamed.phd") else { return };
    inputs.heap = renamed;
    inputs.snap = None;
    let out = tempfile::tempdir().unwrap();
    let request =
        ConvertRequest { inputs: &inputs, roots: RootMode::RecoveredOnly, out_dir: out.path(), timestamp_ms: Some(0) };
    let c = convert(&request, &mut Silent).unwrap();
    assert_eq!(c.roots.thread_roots, 0);
    assert_eq!(c.roots.mode, RootMode::SyntheticAnchors);
    assert_eq!(c.evidence[0].tone, Tone::Warning);
    assert!(c.evidence[0].detail.starts_with("Capture identity is incomplete."), "{}", c.evidence[0].detail);
    assert_eq!(c.evidence.last().unwrap().title, "Roots");
    drop(out);
    inputs.javacore.as_mut().unwrap().stated = true;
    let c = check(inputs, &golden);
    assert_eq!(c.roots.thread_roots, 24);
    assert!(c.evidence[0].detail.starts_with("Operator confirmed the capture association."));
}

fn ibm8_inputs(stated: bool) -> Option<RunInputs> {
    Some(RunInputs {
        heap: member("browser-test/ibm8", ".phd")?,
        heap_kind: DumpKind::Phd,
        javacore: companion(&member("browser-test/ibm8", ".txt")?, 0, stated),
        snap: companion(&member("browser-test/ibm8", ".trc")?, 0, stated),
        core: companion(&member("browser-test/ibm8", ".dmp")?, 15, stated),
    })
}

/// check.cjs: the capture PHD with the IBM Java 8 companions, even confirmed, joins nothing and
/// recovers nothing: every card warns.
#[test]
fn mismatched_companions_only_warn() {
    let (Some((cap, golden)), Some(ibm)) = (capture_inputs(), ibm8_inputs(true)) else { return };
    let inputs = RunInputs { heap: cap.heap, heap_kind: DumpKind::Phd, ..ibm };
    let out = tempfile::tempdir().unwrap();
    let expected = fs::read(&golden).unwrap();
    let request = ConvertRequest {
        inputs: &inputs,
        roots: RootMode::SyntheticAnchors,
        out_dir: out.path(),
        timestamp_ms: Some(golden_timestamp(&expected)),
    };
    let c = convert(&request, &mut Silent).unwrap();
    assert_eq!(c.roots.recovered(), 0);
    assert!(c.coverage.is_none());
    let titles: Vec<_> = c.evidence.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Javacore", "Snap trace", "System core"]);
    assert!(c.evidence.iter().all(|e| e.tone == Tone::Warning), "{:?}", c.evidence);
    assert!(c.evidence.iter().all(|e| e.detail.starts_with("Process IDs disagree.")), "{:?}", c.evidence);
}

/// The full gate: 321 MB of output compared byte for byte.
#[test]
#[ignore]
fn ibm8_matches_workbench() {
    let (Some(inputs), Some(golden)) = (ibm8_inputs(false), fixture("browser-test/web-ibm8.hprof")) else { return };
    let (c, csv) = check_with_csv(inputs, &golden);
    if let Some(expected) = fixture("browser-test/ibm-fallback.csv") {
        assert_eq!(csv.as_deref(), Some(&fs::read(expected).unwrap()[..]), "fallback CSV");
    }
    for card in &c.evidence {
        eprintln!("{}: {}", card.title, card.detail);
    }
    eprintln!("{:?}\n{:?}", c.roots, c.coverage);
    // ibm-readback.json and ibm-coverage.txt, written by the workbench for the same export.
    assert_eq!(c.roots.thread_roots, 85);
    assert_eq!(c.roots.stack_frames, 278);
    assert_eq!(c.roots.omitted_frames, 284);
    assert_eq!(c.roots.recovered(), 4437);
    assert_eq!(c.roots.permanent_classes, 4298);
    assert_eq!(c.roots.jni_globals, 47);
    let cov = c.coverage.as_ref().unwrap();
    assert_eq!(
        (cov.primitive_bytes, cov.primitive_arrays, cov.object_arrays, cov.array_fallbacks, cov.empty_arrays),
        (215_238_555, 191_819, 115_952, 54, 16_853)
    );
    assert_eq!((cov.named_objects, cov.field_fallbacks), (1_001_666, 4));
    assert_eq!((cov.instance_field_declarations, cov.static_values, cov.loader_links), (38_543, 39_298, 18_325));
    let core = c.evidence.iter().find(|e| e.title == "System core").unwrap();
    assert_eq!(
        core.detail,
        "Capture filenames agree on PID and time within 2 s. 64-bit ELF, 368 file-backed memory segments, JVM PID 3576, ELF process PID 4504. DDR layout verified. 38543 named instance field declarations and 39298 static values. 18325 class loader links. 4298 permanent class roots, 92 VM thread roots and 47 JNI global roots matched the PHD. Export checks individual objects and arrays. Browse an object address to see its core bytes."
    );
    let javacore = c.evidence.iter().find(|e| e.title == "Javacore").unwrap();
    assert_eq!(
        javacore.detail,
        "Capture filenames agree on PID and time. 95 thread records. 85 type-checked thread roots, 278 stack frames and 14116 class loader links in HPROF. 284 frames have an unresolved or ambiguous declaring class."
    );
    assert!(c.evidence.iter().all(|e| e.tone == Tone::Good));
}

/// The constructed big-endian cores of `work/revision-test/fixtures` (`fixtures.py`): an AIX
/// process core and z/OS DR2 pages plain, RDW-wrapped and variable-blocked, each holding a
/// J9RAS, a DDR subset and an `int[]` that straddles two non-adjacent pages. `check.hprof` in
/// each folder is the workbench's export of the PHD with that core (`revision-test/companions.cjs`).
#[test]
fn constructed_cores_match_workbench() {
    for variant in ["AIX", "zOS", "zOS-RDW", "zOS-VB"] {
        let dir = format!("revision-test/fixtures/{variant}");
        let (Some(phd), Some(core), Some(golden)) =
            (member(&dir, ".phd"), member(&dir, ".dmp"), fixture(&format!("{dir}/check.hprof")))
        else {
            continue;
        };
        let inputs = RunInputs {
            heap: phd,
            heap_kind: DumpKind::Phd,
            javacore: None,
            snap: None,
            core: companion(&core, 15, false),
        };
        let c = check(inputs, &golden);
        let cov = c.coverage.as_ref().expect("recovery");
        assert_eq!((cov.primitive_arrays, cov.primitive_bytes), (1, 12), "{variant}");
        let card = &c.evidence[0];
        assert_eq!(card.tone, Tone::Good, "{variant}: {}", card.detail);
        eprintln!("{variant}: {}", card.detail);
    }
}

/// `revision-test/companions.cjs`: a Snap slot holding XZ data warns with the detected format
/// and leading bytes, and the conversion goes on.
#[test]
fn unreadable_snap_warns_with_diagnostic() {
    let (Some((mut inputs, golden)), Some(wrong)) = (capture_inputs(), fixture("revision-test/fixtures/wrong.trc"))
    else {
        return;
    };
    inputs.snap = companion(&wrong, 0, false);
    let c = check(inputs, &golden);
    let card = c.evidence.iter().find(|e| e.title == "wrong.trc").unwrap();
    assert_eq!(card.tone, Tone::Warning);
    assert!(card.detail.contains("XZ") && card.detail.contains("first bytes"), "{}", card.detail);
    assert!(c.snap.is_none());
}

/// Every companion of the capture set inside one ZIP or tar.gz, given as the heap dump alone.
#[test]
fn archived_capture_matches_workbench() {
    let Some((_, golden)) = capture_inputs() else { return };
    for archive in ["capture.zip", "capture.tar.gz"] {
        let Some(path) = fixture(&format!("revision-test/fixtures/{archive}")) else { continue };
        let inputs = RunInputs { heap: path, heap_kind: DumpKind::Phd, javacore: None, snap: None, core: None };
        let c = check(inputs, &golden);
        assert_eq!(c.roots.thread_roots, 24, "{archive}");
        assert_eq!(c.evidence[0].title, "Capture containers");
        assert!(c.snap.is_some(), "{archive}");
        eprintln!("{archive}: {}", c.evidence[0].detail);
    }
}
