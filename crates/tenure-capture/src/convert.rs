//! The capture half of a run: from input files to a checked HPROF.
//!
//! This is the workbench's `analyze()` followed by `export` (`work/browser-src/worker.js`), as
//! one call. The engine invokes it on a worker thread and then hands the HPROF to the analyzer.
//!
//! Stages, in the workbench's order: read the PHD header, build the catalogue in one pass over
//! the records, write the HPROF in a second pass, then read it back with the independent
//! validator against the catalogue's counts. Companions are read before the catalogue (their
//! thread, loader and root addresses are what the catalogue pass looks for), joined after it,
//! and reach the writer through [`crate::hprof::Companions`]. A companion that cannot be read
//! or does not belong to the heap dump becomes a warning card; the run carries on without it.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use tenure_core::report::{
    Coverage, EvidenceCard, JavacoreSummary, RootSummary, SnapSummary, SourceSummary, Tone, Validation,
};
use tenure_core::{Progress, RootMode, RunInputs, Stage};

use tenure_core::{DumpKind, Stamp};

use crate::catalog::{catalog, Catalog, IdSet};
use crate::containers::{short_name, unwrap_with_budget, Expansion, Extra, Location};
use crate::ddr::{compatible_layout, ArrayRecovery};
use crate::error::{CaptureError, Result};
use crate::fields::{attach_fields, vm_root_candidates, CoreRecovery, Native};
use crate::hprof::{write_hprof, Companions, JniRoot, Recovery, VmThread, WriteRequest};
use crate::input::Input;
use crate::javacore::Javacore;
use crate::join::{join_loaders, join_threads, thread_class, ThreadJoin};
use crate::phd::Phd;
use crate::sniff::{signature, SigKind};
use crate::snap::Snap;
use crate::syscore::{read_core, CoreFile};
use crate::text::{js_space, js_trim};
use crate::validate::{validate_hprof, Expected};

/// How a conversion talks back to whoever is running it.
pub trait Observer {
    fn progress(&mut self, progress: Progress);
    /// Polled between record batches (every 32,768 records). Return `true` to stop; the
    /// conversion then fails with [`CaptureError::Cancelled`] and removes its partial output.
    fn cancelled(&self) -> bool {
        false
    }
}

/// An observer that ignores everything, for tests and tools.
pub struct Silent;
impl Observer for Silent {
    fn progress(&mut self, _progress: Progress) {}
}

pub struct ConvertRequest<'a> {
    pub inputs: &'a RunInputs,
    pub roots: RootMode,
    /// Directory for the HPROF, unwrapped container members and the fallback CSV. Created if
    /// missing. The caller owns its lifetime.
    pub out_dir: &'a Path,
    /// HPROF header timestamp, milliseconds since the Unix epoch. The workbench used the PHD's
    /// last-modified time; passing it explicitly keeps exports reproducible.
    pub timestamp_ms: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct Conversion {
    pub hprof: PathBuf,
    pub source: SourceSummary,
    /// One card per input: how it was matched and what it contributed. Same wording as the
    /// workbench's cards.
    pub evidence: Vec<EvidenceCard>,
    pub coverage: Option<Coverage>,
    pub roots: RootSummary,
    pub validation: Validation,
    pub javacore: Option<JavacoreSummary>,
    pub snap: Option<SnapSummary>,
}

/// Progress for one stage: reports whole-percent changes and polls for cancellation.
struct Ticker<'a> {
    observer: &'a mut dyn Observer,
    stage: Stage,
    detail: &'static str,
    last: i32,
}

impl<'a> Ticker<'a> {
    /// Enter a stage; a cancellation requested before it starts stops here.
    fn start(observer: &'a mut dyn Observer, stage: Stage, detail: &'static str) -> Result<Self> {
        if observer.cancelled() {
            return Err(CaptureError::Cancelled);
        }
        observer.progress(Progress::new(stage, Some(0.0), detail));
        Ok(Ticker { observer, stage, detail, last: 0 })
    }

    fn tick(&mut self, fraction: f64) -> Result<()> {
        if self.observer.cancelled() {
            return Err(CaptureError::Cancelled);
        }
        let percent = (fraction * 100.0).floor() as i32;
        if percent != self.last {
            self.last = percent;
            self.observer.progress(Progress::new(self.stage, Some(fraction as f32), self.detail));
        }
        Ok(())
    }
}

/// Removes partial output (the HPROF under its temporary name, a started CSV) unless the
/// conversion completes.
struct Partial(Vec<PathBuf>);

impl Drop for Partial {
    fn drop(&mut self) {
        for path in self.0.drain(..) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Where a companion comes from: the request, or a member next to the heap dump in its archive.
struct Source {
    location: Location,
    /// The user confirmed the pair.
    stated: bool,
    /// Largest accepted capture-time distance, milliseconds.
    tolerance_ms: i64,
}

/// A companion that could not be used: a warning card, as the workbench showed, and the run
/// goes on without it. Cancellation is the one error that stops the run.
fn unusable(cards: &mut Vec<EvidenceCard>, title: String, input: Option<&Input>, e: CaptureError) -> Result<()> {
    if matches!(&e, CaptureError::Cancelled) || matches!(&e, CaptureError::Io(io) if io.kind() == std::io::ErrorKind::FileTooLarge) {
        return Err(e);
    }
    let message = e.to_string();
    let detail = match input {
        Some(input) => signature(input).diagnostic(&message),
        None => message,
    };
    cards.push(EvidenceCard { title, detail, tone: Tone::Warning });
    Ok(())
}

/// Unwrap and map one companion (`unwrapCapture` in `companion`). `None` after a warning card.
fn open_companion(
    source: &Source,
    budget: &Expansion,
    role: DumpKind,
    dir: &Path,
    notes: &mut Vec<String>,
    cards: &mut Vec<EvidenceCard>,
    observer: &mut dyn Observer,
) -> Result<Option<Input>> {
    let opened = if source.location.steps.is_empty() {
        Input::open_cancellable(&source.location.archive, &|| observer.cancelled())
    } else {
        Err(CaptureError::format(""))
    };
    let needs_unwrap = match &opened {
        Ok(input) => {
            let kind = signature(input).kind;
            kind.is_container() || kind.is_unsupported_container()
        }
        Err(_) => !source.location.steps.is_empty(),
    };
    if !needs_unwrap {
        return match opened {
            Ok(input) => Ok(Some(input)),
            Err(e) => {
                unusable(cards, source.location.display_name(), None, e)?;
                Ok(None)
            }
        };
    }
    match unwrap_with_budget(&source.location, role, dir, notes, budget, observer).and_then(|u| {
        let input = Input::open_cancellable(&u.path, &|| observer.cancelled())?;
        Ok(input.renamed(u.name.as_str()))
    }) {
        Ok(input) => Ok(Some(input)),
        Err(e) => {
            unusable(cards, source.location.display_name(), opened.as_ref().ok(), e)?;
            Ok(None)
        }
    }
}

/// The identity facts `association` compares.
struct Identity<'a> {
    name: &'a str,
    internal: &'a str,
    pid: u64,
    build: &'a str,
    width: u64,
}

/// `association`: whether a companion belongs to the same capture event as the heap dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Association {
    pub ok: bool,
    pub reason: String,
}

fn verdict(ok: bool, reason: impl Into<String>) -> Association {
    Association { ok, reason: reason.into() }
}

/// Port of `association` in `companions.js`. `tolerance_ms` is how far apart (by filename
/// stamps) the two captures may be and still join without confirmation.
fn association(phd: &Phd, other: &Identity<'_>, stated: bool, tolerance_ms: i64) -> Association {
    let a = Stamp::parse(phd.name());
    let external = Stamp::parse(other.name);
    let internal = Stamp::parse(other.internal);
    if let (Some(e), Some(i)) = (external, internal) {
        if e.pid != i.pid || e.distance(&i) * 1000 > 15000 {
            return verdict(false, "Companion filename conflicts with its embedded identity.");
        }
    }
    let b = internal.or(external);
    let pid = other.pid;
    if a.is_some_and(|a| pid != 0 && a.pid as u64 != pid)
        || b.is_some_and(|b| pid != 0 && b.pid as u64 != pid)
        || matches!((a, b), (Some(a), Some(b)) if a.pid != b.pid)
    {
        return verdict(false, "Process IDs disagree.");
    }
    let normalize = |s: &str| js_trim(s).split(js_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if !phd.build.is_empty() && !other.build.is_empty() && normalize(&phd.build) != normalize(other.build) {
        return verdict(false, "JVM build strings disagree.");
    }
    if other.width != 0 && phd.width as u64 != other.width {
        return verdict(false, "Pointer widths disagree.");
    }
    if let (Some(a), Some(b)) = (a, b) {
        let delta = a.distance(&b) * 1000;
        if delta > 15000 {
            let secs = delta / 1000;
            return if stated {
                verdict(true, format!("Operator confirmed this event. The capture filenames agree on PID and are {secs} seconds apart."))
            } else {
                verdict(false, format!("Capture times are {secs} seconds apart. Confirm the same event to join these files."))
            };
        }
        if delta <= tolerance_ms {
            let within = if delta > 0 { format!(" within {} s.", delta / 1000) } else { ".".to_string() };
            return verdict(true, format!("Capture filenames agree on PID and time{within}"));
        }
    }
    if stated {
        verdict(true, "Operator confirmed the capture association.")
    } else {
        verdict(false, "Capture identity is incomplete. Confirm the same event to enable address joins.")
    }
}

fn tone(warn: bool) -> Tone {
    if warn {
        Tone::Warning
    } else {
        Tone::Good
    }
}

/// Run stages 1–6 of DESIGN.md §5: the workbench's `analyze` followed by its `export`.
pub fn convert(request: &ConvertRequest<'_>, observer: &mut dyn Observer) -> Result<Conversion> {
    observer.progress(Progress::new(Stage::Read, None, "Reading dump headers"));
    let inputs = request.inputs;
    let dir = request.out_dir;
    let budget = Expansion::for_cache(dir);
    let outer = Input::open_cancellable(&inputs.heap, &|| observer.cancelled())?;
    let modified = outer.modified();
    let outer_sig = signature(&outer);
    let mut notes: Vec<String> = Vec::new();
    let mut extra: Vec<Extra> = Vec::new();
    let input = if outer_sig.kind.is_container() || outer_sig.kind.is_unsupported_container() {
        fs::create_dir_all(dir)?;
        let u = unwrap_with_budget(&Location::file(&inputs.heap), DumpKind::Phd, dir, &mut notes, &budget, observer)?;
        extra = u.extra;
        Input::open_cancellable(&u.path, &|| observer.cancelled())?.renamed(u.name.as_str())
    } else {
        outer
    };
    let sig = signature(&input);
    if sig.kind == SigKind::Hprof {
        return Err(CaptureError::format(sig.diagnostic("This heap dump is already an HPROF and needs no conversion.")));
    }
    // A PHD that ends early keeps its truncation offset; anything else gets the diagnostic with
    // the detected format and leading bytes, as the workbench showed.
    let phd = match Phd::open(input) {
        Ok(phd) => phd,
        Err(e @ CaptureError::Truncated { .. }) if sig.kind == SigKind::Phd => return Err(e),
        Err(e @ (CaptureError::Format(_) | CaptureError::Truncated { .. })) => {
            return Err(CaptureError::Format(sig.diagnostic(&e.to_string())))
        }
        Err(e) => return Err(e),
    };

    // Companions, in the workbench's order. One that cannot be read becomes a warning card.
    let mut cards: Vec<EvidenceCard> = Vec::new();
    let source = |c: &Option<tenure_core::run::Companion>, role: DumpKind, min_tolerance: i64| -> Option<Source> {
        match c {
            Some(c) => Some(Source {
                location: Location::file(&c.path),
                stated: c.stated,
                tolerance_ms: (c.tolerance_secs.saturating_mul(1000)).max(min_tolerance),
            }),
            None => extra.iter().find(|x| x.role == role).map(|x| Source {
                location: x.location.clone(),
                stated: false,
                tolerance_ms: min_tolerance,
            }),
        }
    };
    let java_source = source(&inputs.javacore, DumpKind::Javacore, 0);
    let snap_source = source(&inputs.snap, DumpKind::Snap, 0);
    // The workbench always allowed a core 15 s, the spread of one dump event's files.
    let core_source = source(&inputs.core, DumpKind::Core, 15_000);
    if java_source.is_some() || snap_source.is_some() || core_source.is_some() {
        fs::create_dir_all(dir)?;
    }

    let mut jc: Option<(Javacore, bool)> = None;
    if let Some(src) = &java_source {
        if let Some(input) = open_companion(src, &budget, DumpKind::Javacore, dir, &mut notes, &mut cards, observer)? {
            match Javacore::read(&input) {
                Ok(j) => jc = Some((j, src.stated)),
                Err(e) => unusable(&mut cards, input.name().to_string(), Some(&input), e)?,
            }
        }
    }
    let mut snap: Option<Snap> = None;
    if let Some(src) = &snap_source {
        if let Some(input) = open_companion(src, &budget, DumpKind::Snap, dir, &mut notes, &mut cards, observer)? {
            match Snap::read(&input) {
                Ok(s) => snap = Some(s),
                Err(e) => unusable(&mut cards, input.name().to_string(), Some(&input), e)?,
            }
        }
    }
    let mut core: Option<CoreFile> = None;
    if let Some(src) = &core_source {
        if observer.cancelled() {
            return Err(CaptureError::Cancelled);
        }
        observer.progress(Progress::new(Stage::Read, None, "Reading system core"));
        if let Some(input) = open_companion(src, &budget, DumpKind::Core, dir, &mut notes, &mut cards, observer)? {
            let kind = signature(&input).kind;
            if kind != SigKind::JavacoreText {
                let diag = input.clone();
                match read_core(input, &phd, kind) {
                    Ok(c) => core = Some(c),
                    Err(e) => unusable(&mut cards, diag.name().to_string(), Some(&diag), e)?,
                }
            } else {
                match Javacore::read(&input) {
                    Ok(report) => {
                        let original = if report.internal.is_empty() { "" } else { short_name(&report.internal) };
                        let identity: Vec<String> = [
                            if !original.is_empty() && original != input.name() {
                                format!("recorded as {original}")
                            } else {
                                String::new()
                            },
                            if report.pid != 0 { format!("PID {}", report.pid) } else { String::new() },
                            report.date.clone(),
                        ]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect();
                        let identity = identity.join(" · ");
                        let usage = match &jc {
                            Some((j, _)) => format!("Using {} from the Javacore input.", j.name),
                            None => "Using this report as the javacore companion.".to_string(),
                        };
                        cards.push(EvidenceCard {
                            title: "System core".to_string(),
                            detail: format!(
                                "{} is a javacore text report{}. {usage} For core memory, select the binary system dump listed in the JVM log under “JVMDUMP010I System dump written to”.",
                                input.name(),
                                if identity.is_empty() { String::new() } else { format!(" ({identity})") }
                            ),
                            tone: Tone::Warning,
                        });
                        if jc.is_none() {
                            jc = Some((report, src.stated));
                        }
                    }
                    Err(e) => unusable(&mut cards, input.name().to_string(), Some(&input), e)?,
                }
            }
        }
    }

    // Associations.
    let ja = jc.as_ref().map(|(j, stated)| {
        let id = Identity { name: &j.name, internal: &j.internal, pid: j.pid, build: &j.build, width: 0 };
        association(&phd, &id, *stated, java_source.as_ref().map_or(0, |s| s.tolerance_ms))
    });
    let sa = snap.as_ref().map(|s| {
        let id = Identity { name: &s.name, internal: "", pid: 0, build: &s.build, width: s.width.unwrap_or(0) as u64 };
        let src = snap_source.as_ref().expect("a Snap was read");
        association(&phd, &id, src.stated, src.tolerance_ms)
    });
    let core_src = core_source.as_ref();
    let supported = match &core {
        Some(CoreFile::Supported(c)) => Some(&**c),
        _ => None,
    };
    let mut ca = supported.map(|c| {
        let id = Identity { name: &c.name, internal: "", pid: c.pid(), build: "", width: c.width as u64 };
        let src = core_src.expect("a core was read");
        association(&phd, &id, src.stated, src.tolerance_ms)
    });
    if let (Some(a), Some(c)) = (&ca, supported) {
        let stated = core_src.is_some_and(|s| s.stated);
        if a.ok && c.pid() == 0 && !stated && c.os_pid != 0 && Stamp::parse(phd.name()).map(|s| s.pid as u64) != Some(c.os_pid) {
            ca = Some(verdict(
                false,
                "The ELF process note may identify a forked process. Confirm the capture event for raw memory browsing.",
            ));
        }
    }
    let java_ok = ja.as_ref().is_some_and(|a| a.ok);
    let snap_ok = sa.as_ref().is_some_and(|a| a.ok);
    let core_ok = ca.as_ref().is_some_and(|a| a.ok);
    let matched_core = supported.filter(|_| core_ok);

    let mut candidates = IdSet::default();
    if let Some((j, _)) = jc.as_ref().filter(|_| java_ok) {
        candidates.extend(j.by_object.keys().copied());
        candidates.extend(j.loaders.keys().copied());
    }
    let native = matched_core.filter(|c| compatible_layout(c, &phd)).and_then(Native::new);
    let roots = native.as_ref().map(vm_root_candidates).unwrap_or_default();
    candidates.extend(roots.threads.iter().copied());
    candidates.extend(roots.jni.iter().map(|r| r.id));

    let mut cat = {
        let mut ticker = Ticker::start(&mut *observer, Stage::Read, "Indexing PHD classes and objects")?;
        catalog(&phd, &candidates, &mut |f| ticker.tick(f))?
    };

    // Joins: javacore threads and loaders, then the VM's own thread list and JNI globals.
    Ticker::start(&mut *observer, Stage::Join, "Joining threads and class loaders")?;
    let threads = match &jc {
        Some((j, _)) if java_ok => join_threads(j, &cat),
        _ => ThreadJoin::default(),
    };
    let loaders = match &jc {
        Some((j, _)) if java_ok => join_loaders(j, &mut cat),
        _ => 0,
    };
    let thread_ids: IdSet = threads.joined.iter().map(|t| t.id).collect();
    let mut vm_threads: Vec<VmThread> = Vec::new();
    let mut confirmed_threads = 0u64;
    for &id in &roots.threads {
        if thread_class(&cat, id).is_some() {
            confirmed_threads += 1;
            if !thread_ids.contains(&id) {
                let serial = (threads.joined.len() + vm_threads.len() + 1) as u32;
                vm_threads.push(VmThread { id, serial });
            }
        }
    }
    let jni: Vec<JniRoot> = roots.jni.iter().copied().filter(|r| cat.matches.contains_key(&r.id)).collect();
    let fields = match &native {
        Some(n) => {
            Ticker::start(&mut *observer, Stage::Recover, "Reading VM classes and field layouts")?;
            Some(attach_fields(n, &mut cat))
        }
        None => None,
    };
    let meta = fields.as_ref().map(|f| f.meta).unwrap_or_default();
    let real_roots = (threads.joined.len() + vm_threads.len() + jni.len()) as u64 + meta.sticky;
    let frames = threads.frames();

    if let Some((j, _)) = &jc {
        let a = ja.as_ref().expect("associated above");
        cards.push(EvidenceCard {
            title: "Javacore".to_string(),
            detail: format!(
                "{} {} thread records. {} type-checked thread roots, {frames} stack frames and {loaders} class loader links in HPROF.{}",
                a.reason,
                j.threads.len(),
                threads.joined.len(),
                if threads.omitted_frames > 0 {
                    format!(" {} frames have an unresolved or ambiguous declaring class.", threads.omitted_frames)
                } else {
                    String::new()
                }
            ),
            tone: tone(!a.ok),
        });
    }
    if let Some(s) = &snap {
        let a = sa.as_ref().expect("associated above");
        let overlap = match &jc {
            Some((j, _)) if a.ok && java_ok => {
                j.threads.iter().filter(|t| !t.vm.is_empty() && s.names.contains_key(&t.vm)).count()
            }
            _ => 0,
        };
        cards.push(EvidenceCard {
            title: "Snap trace".to_string(),
            detail: format!(
                "{} {}{} trace thread IDs{}. Trace context is shown below.{}",
                a.reason,
                if s.formatted { "Formatted trace, ".to_string() } else { format!("{} trace buffers, ", s.buffers) },
                s.names.len(),
                if java_ok && a.ok { format!(", {overlap} also present in the javacore") } else { String::new() },
                if s.trailing.unwrap_or(0) > 0 { " Final partial buffer ignored." } else { "" }
            ),
            tone: tone(!a.ok),
        });
    }
    match &core {
        Some(CoreFile::Supported(c)) => {
            let a = ca.as_ref().expect("associated above");
            let mut detail = format!(
                "{} {}-bit {}, {} file-backed memory segments{}{}{}.",
                a.reason,
                c.width as u32 * 8,
                c.format,
                c.segments(),
                c.asid.map_or(String::new(), |asid| format!(", ASID {asid}")),
                if c.pid() != 0 { format!(", JVM PID {}", c.pid()) } else { String::new() },
                if c.os_pid != 0 { format!(", ELF process PID {}", c.os_pid) } else { String::new() },
            );
            if native.is_some() {
                detail.push_str(&format!(
                    " DDR layout verified. {} named instance field declarations and {} static values. {} class loader links. {} permanent class roots, {confirmed_threads} VM thread roots and {} JNI global roots matched the PHD. {}Export checks individual objects and arrays.",
                    meta.instance_fields,
                    meta.static_fields,
                    meta.loaders,
                    meta.sticky,
                    jni.len(),
                    if roots.issues.is_empty() { String::new() } else { format!("{}. ", roots.issues.join(", ")) }
                ));
            } else if a.ok {
                detail.push_str(if c.ddr.is_some() {
                    " Typed recovery requires a compatible IBM Java 8 object layout and a v6 PHD."
                } else {
                    " No embedded JVM layout was verified in the scanned memory ranges. Typed values are unavailable."
                });
            }
            if a.ok {
                detail.push_str(" Browse an object address to see its core bytes.");
            }
            if c.truncated > 0 {
                detail.push_str(&format!(" {} segments are truncated.", c.truncated));
            }
            cards.push(EvidenceCard { title: "System core".to_string(), detail, tone: tone(!a.ok) });
        }
        Some(CoreFile::Unsupported { detail, .. }) => {
            cards.push(EvidenceCard { title: "System core".to_string(), detail: detail.clone(), tone: Tone::Warning });
        }
        None => {}
    }
    if !notes.is_empty() {
        cards.insert(
            0,
            EvidenceCard { title: "Capture containers".to_string(), detail: notes.join(" · "), tone: Tone::Neutral },
        );
    }

    // Recovered roots: javacore threads, VM threads, JNI globals and permanent classes. With
    // none, "recovered only" falls back to anchors, as in the workbench.
    let recovered_only = request.roots == RootMode::RecoveredOnly && real_roots > 0;
    if request.roots == RootMode::RecoveredOnly && !recovered_only {
        cards.push(EvidenceCard {
            title: "Roots".to_string(),
            detail: "No GC roots were recovered from companion files, so the HPROF keeps the synthetic class anchors."
                .to_string(),
            tone: Tone::Neutral,
        });
    }

    let timestamp_ms =
        request.timestamp_ms.or(Some(modified).filter(|&m| m != 0)).unwrap_or_else(now_ms).max(0) as u64;

    let source_core = match (&native, &fields) {
        (Some(n), Some(f)) => ArrayRecovery::new(n.core, &phd, &cat).map(|arrays| CoreRecovery {
            arrays,
            catalog: &cat,
            layouts: &f.layouts,
        }),
        _ => None,
    };
    let recovery = source_core.as_ref().map(|s| Recovery {
        source: s,
        vm_threads: vm_threads.clone(),
        jni: jni.clone(),
        instance_fields: meta.instance_fields,
    });

    fs::create_dir_all(dir)?;
    let stem = hprof_name(phd.name());
    let path = dir.join(&stem);
    let temp = dir.join(format!("{stem}.partial"));
    let csv = dir.join(format!("{stem}.fallback.csv"));
    let _ = fs::remove_file(&csv);
    let mut partial = Partial(vec![temp.clone(), csv.clone()]);
    let written = {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&temp)?;
        crate::sparse::mark_sparse(&file)?;
        let req = WriteRequest {
            phd: &phd,
            catalog: &cat,
            companions: Companions { threads: &threads.joined, recovery: recovery.as_ref() },
            timestamp_ms,
            recovered_only,
            fallback_csv: Some(&csv),
        };
        let mut ticker = Ticker::start(&mut *observer, Stage::Write, "Writing HPROF")?;
        write_hprof(&req, file, &mut |f| ticker.tick(f))?
    };
    drop(recovery);

    let validation = {
        let mut ticker = Ticker::start(&mut *observer, Stage::Check, "Checking HPROF structure")?;
        let output = Input::open_cancellable(&temp, &|| ticker.observer.cancelled())?;
        let expected = expected_counts(&cat, real_roots, recovered_only);
        validate_hprof(&output, Some(&expected), &mut |f| ticker.tick(f))?
    };
    debug_assert_eq!(validation.bytes, written.bytes);
    fs::rename(&temp, &path)?;
    partial.0.clear();

    let stats = cat.stats;
    let source = SourceSummary {
        name: phd.name().to_string(),
        phd_version: phd.version,
        pointer_bytes: phd.width,
        build: phd.build.clone(),
        records: stats.records,
        classes: stats.classes,
        instances: stats.instances,
        object_arrays: stats.object_arrays,
        primitive_arrays: stats.primitive_arrays,
        placeholder_bytes: stats.placeholder_bytes,
        synthesized_array_classes: stats.synthesized_arrays,
        anchors: stats.anchors,
    };
    let roots = RootSummary {
        mode: if recovered_only { RootMode::RecoveredOnly } else { RootMode::SyntheticAnchors },
        thread_roots: threads.joined.len() as u64,
        vm_thread_roots: vm_threads.len() as u64,
        jni_globals: jni.len() as u64,
        permanent_classes: meta.sticky,
        synthetic_anchors: if recovered_only { 0 } else { stats.anchors },
        stack_frames: frames,
        omitted_frames: threads.omitted_frames,
    };
    let coverage = written.coverage.map(|c| Coverage {
        primitive_arrays: c.primitive,
        primitive_bytes: c.bytes,
        object_arrays: c.arrays,
        array_fallbacks: c.fallback,
        empty_arrays: c.empty,
        named_objects: c.named_objects,
        field_fallbacks: c.field_fallback,
        instance_field_declarations: meta.instance_fields,
        static_values: meta.static_fields,
        loader_links: meta.loaders,
        fallback_csv: written.fallback_csv.clone(),
    });
    let javacore = jc.as_ref().map(|(j, _)| {
        let mut summary = j.summary();
        for row in &mut summary.threads {
            row.joined = row.object_id.is_some_and(|id| thread_ids.contains(&id));
        }
        if let (Some(s), true) = (&snap, java_ok && snap_ok) {
            for (row, t) in summary.threads.iter_mut().zip(&j.threads) {
                if !t.vm.is_empty() {
                    row.snap_name = s.names.get(&t.vm).cloned();
                }
            }
        }
        summary
    });
    observer.progress(Progress::new(Stage::Check, Some(1.0), "HPROF checked"));
    Ok(Conversion {
        hprof: path,
        source,
        evidence: cards,
        coverage,
        roots,
        validation,
        javacore,
        snap: snap.as_ref().map(Snap::summary),
    })
}

/// What the validator must find in an export of `cat` (the workbench's `expected`).
pub fn expected_counts(cat: &Catalog, real_roots: u64, recovered_only: bool) -> Expected {
    let anchors = cat.stats.anchors;
    Expected {
        classes: cat.types.len() as u64 - if recovered_only { anchors } else { 0 },
        instances: cat.stats.instances,
        object_arrays: cat.stats.object_arrays,
        primitive_arrays: cat.stats.primitive_arrays,
        roots: real_roots + if recovered_only { 0 } else { anchors },
    }
}

/// `heapdump.….phd` → `heapdump.….hprof`; any other name gets `.hprof` appended.
fn hprof_name(phd: &str) -> String {
    let base = if phd.is_empty() { "heapdump" } else { phd };
    match base.len().checked_sub(4) {
        Some(i) if base.is_char_boundary(i) && base[i..].eq_ignore_ascii_case(".phd") => {
            format!("{}.hprof", &base[..i])
        }
        _ => format!("{base}.hprof"),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_names() {
        assert_eq!(hprof_name("heapdump.20200804.025944.3576.0002.phd"), "heapdump.20200804.025944.3576.0002.hprof");
        assert_eq!(hprof_name("dump.PHD"), "dump.hprof");
        assert_eq!(hprof_name("renamed"), "renamed.hprof");
    }
}
