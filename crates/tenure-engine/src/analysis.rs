//! Stage 7: the heap analysis itself.
//!
//! Runs the vendored HeapLens indexed backend (`vendor/hprof-analyzer`) in process: map the
//! HPROF, price the index, choose memory or disk storage (DESIGN.md §5), build the structure
//! with the run's cancel flag, then the dominator tree, suspects and waste. The result is
//! wrapped as a [`HeapModel`] that the query thread can ask from then on.

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hprof_analyzer::indexed::estimate::{estimate, Estimate};
use hprof_analyzer::indexed::progress::Observation;
use hprof_analyzer::indexed::storage::{admission_ceiling, admission_room, load_structure_observed, ResourceError, Room, StorageMode, StorageOptions};
use hprof_analyzer::indexed::{HeapAnalysis, IndexedAnalysisState};
use hprof_analyzer::quick_scan::{scan_shallow_cancellable, ScanLimits};
use hprof_analyzer::{ClassHistogramEntry, HeapSummary, LeakSuspect, ObjectReport};
use memmap2::Mmap;
use tenure_core::report::*;
use tenure_core::{Progress, Stage};

use crate::disk;
use crate::model::{Answer, HeapModel, Query, RetainedDrop};

/// What the analyzer reports while it works.
pub enum Observed {
    Progress(Progress),
    /// Totals and the shallow histogram are in the report: phase 1 finished, or the full
    /// analysis was refused and the class list was read on its own (see [`Shortage`]).
    Shallow(RunReport),
}

/// Where one analysis may put things and how much memory the machine has.
#[derive(Debug, Clone)]
pub struct Resources {
    /// Installed physical memory; the index stays in memory if it fits in half of it.
    pub physical_memory_bytes: u64,
    /// Directory for a disk-backed index. Created only when disk storage is chosen, and
    /// removed again if the analysis fails or is cancelled.
    pub index_dir: PathBuf,
}

/// Bytes the dominator pass keeps per object while it runs (nine 4-byte arrays), in mapped
/// files when the index is on disk.
const DOMINATOR_WORK_BYTES_PER_NODE: u64 = 36;

/// Rows returned for one list query at most. Large dominator fan-outs (the super root of a
/// big heap has hundreds of thousands of children) would otherwise flood the interface.
const MAX_ROWS: usize = 5_000;
/// Fields and references listed for one inspected object at most.
const MAX_FIELDS: usize = 1_000;
/// Deepest root path searched.
const MAX_PATH_DEPTH: usize = 200;

/// Point the analyzer's cross-process memory admission records at Tenure's own cache, so a
/// portable install writes nothing outside its data folder.
pub fn prepare(cache_dir: &Path) {
    hprof_analyzer::indexed::storage::set_resource_directory(absolute(cache_dir).join("resources"));
}

/// Analyse one HPROF. `base` carries what the capture stages already put in the report, so a
/// shallow snapshot can be published as a complete partial report.
pub fn analyze(hprof: &Path, base: &RunReport, resources: &Resources, cancel: &AtomicBool, observe: &mut dyn FnMut(Observed)) -> Result<Arc<dyn HeapModel>, String> {
    analyze_with(hprof, base, resources, cancel, observe, &mut || false)
}

/// [`analyze`], with a way to make room. Every loaded result holds a memory reservation in
/// the analyzer's cross-process admission records; when the new analysis would not be
/// admitted even with the disk index, `release` is called to unload the least recently used
/// result (it returns `false` when there is nothing left to release) and admission is tried
/// again.
///
/// When the dump is more than this computer can analyse (see [`Shortage`]) the class list is
/// still read and published as a shallow report before the error is returned, so the user
/// has something to look at.
pub fn analyze_with(
    hprof: &Path,
    base: &RunReport,
    resources: &Resources,
    cancel: &AtomicBool,
    observe: &mut dyn FnMut(Observed),
    release: &mut dyn FnMut() -> bool,
) -> Result<Arc<dyn HeapModel>, String> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    let file = File::open(hprof).map_err(|e| format!("Could not open {}: {e}", hprof.display()))?;
    // SAFETY: the HPROF is Tenure's own output in the run cache, or a dump the user dropped;
    // neither is written while the analysis runs (the watcher only hands over stable files).
    // On Windows the mapping also keeps other programs from deleting or truncating the file
    // until the result is released.
    let mapping = Arc::new(unsafe { Mmap::map(&file) }.map_err(|e| format!("Could not map {}: {e}", hprof.display()))?);
    // The mapping keeps what it needs; holding the handle would only keep the file busier.
    drop(file);

    // Whether a class list is already on the user's screen when something goes wrong.
    let listed = Cell::new(false);
    let observe: &mut dyn FnMut(Observed) = &mut |observed: Observed| {
        listed.set(listed.get() || matches!(observed, Observed::Shallow(_)));
        observe(observed)
    };
    let progress = |stage, fraction: Option<f32>, detail: &str| Observed::Progress(Progress::new(stage, fraction, detail));
    observe(progress(Stage::Index, Some(0.0), "Counting records to size the index"));
    let estimate = estimate(&mapping, StorageOptions::default().edge_buffer_bytes, cancel, &mut |f| {
        observe(progress(Stage::Index, Some(0.2 * f), "Counting records to size the index"));
    })
    .map_err(|e| readable(e, cancel, resources))?;
    let stop = |shortage: Shortage, observe: &mut dyn FnMut(Observed)| stopped_short(shortage, &mapping, base, &estimate, resources, cancel, &listed, observe);

    // What the admission records would grant right now; `None` when it cannot be read (the
    // build then finds out for itself).
    let room = || match admission_room() {
        Ok(room) => Some(room),
        Err(e) => {
            log::debug!("Admission room unknown: {e:#}");
            None
        }
    };
    let fits_memory = |room: Room| room.admits(estimate.memory_bytes, estimate.memory_bytes);
    let fits_disk = |room: Room| room.admits(estimate.disk_bytes, estimate.disk_free_bytes);
    let mut released = 0usize;
    let mut make_room = |observe: &mut dyn FnMut(Observed)| {
        observe(progress(Stage::Index, None, "Closing the least recently used result to make room"));
        let done = release();
        released += done as usize;
        done
    };
    let mut mode = if estimate.memory_bytes <= resources.physical_memory_bytes / 2 { StorageMode::Memory } else { StorageMode::Disk };
    if mode == StorageMode::Memory && room().is_some_and(|room| !fits_memory(room)) {
        // Fits the machine but not what other results leave free: keep them, use the disk index.
        log::info!("Memory storage would not be admitted now; using the disk index");
        mode = StorageMode::Disk;
    }
    if mode == StorageMode::Disk {
        // More than this computer could ever grant one analysis: closing other results or
        // other programs cannot help, so neither is tried or suggested.
        if let Some(ceiling) = admission_ceiling().ok().filter(|ceiling| estimate.disk_bytes > *ceiling) {
            return Err(stop(Shortage::Machine { need: estimate.disk_bytes, ceiling }, observe));
        }
        // Running out of disk halfway costs the minutes already spent; look first.
        if let Some(free) = disk::free_bytes(&resources.index_dir).filter(|free| estimate.index_bytes > *free) {
            return Err(stop(Shortage::Disk { need: estimate.index_bytes, free }, observe));
        }
        while !cancelled() && room().is_some_and(|room| !fits_disk(room)) && make_room(observe) {}
    }
    let outcome = loop {
        let storage = StorageInfo {
            mode: mode.name().to_string(),
            estimated_index_bytes: if mode == StorageMode::Memory { estimate.memory_bytes } else { estimate.disk_bytes },
            physical_memory_bytes: resources.physical_memory_bytes,
        };
        match build(&mapping, base, &estimate, mode, &storage, resources, cancel, observe) {
            // The analyzer checks again at the moment it reserves (other processes, and what
            // the OS reports free, may have changed). When memory storage is refused, use the
            // disk index; when the disk index is refused, release a loaded result and retry.
            Err(e) if !cancelled() && is_refusal(&e) => {
                if mode == StorageMode::Memory {
                    log::info!("Memory storage refused ({e}); using the disk index");
                    mode = StorageMode::Disk;
                } else if make_room(observe) {
                    log::info!("Disk index refused ({e}); released a loaded result, trying again");
                } else {
                    break Err(e);
                }
            }
            other => break other.map(|state| (state, storage)),
        }
    };
    let (state, storage) = match outcome {
        Ok(done) => done,
        Err(e) => {
            // Everything the analyzer had open or mapped below the index directory has been
            // dropped by now (it returned), so the directory can go, Windows included.
            if mode == StorageMode::Disk {
                discard(&resources.index_dir);
            }
            if cancelled() {
                return Err("Cancelled".to_string());
            }
            let refusal = e.chain().find_map(|e| e.downcast_ref::<ResourceError>());
            let full = e.chain().filter_map(|e| e.downcast_ref::<std::io::Error>()).any(disk::is_full);
            return Err(match refusal {
                Some(refusal) => stop(Shortage::Memory { need: refusal.required_mib * MIB, available: refusal.available_mib * MIB, released }, observe),
                None if full => stop(Shortage::DiskFull, observe),
                None => readable(e, cancel, resources),
            });
        }
    };
    Ok(Arc::new(IndexedModel::new(state, mapping, storage)))
}

const MIB: u64 = 1024 * 1024;

/// Why a dump could not be analysed in full on this computer, as opposed to the analysis
/// going wrong. Each has its own sentence, because what the user can do differs: nothing
/// here for the first, close programs for the second, free disk space for the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shortage {
    /// The smallest reservation the analysis can work with is above what this computer
    /// could grant with nothing else running.
    Machine { need: u64, ceiling: u64 },
    /// Not enough memory free at this moment, after closing `released` loaded results.
    Memory { need: u64, available: u64, released: usize },
    /// The working files would not fit on the disk that holds Tenure's cache.
    Disk { need: u64, free: u64 },
    /// That disk filled up while the working files were being written.
    DiskFull,
}

/// The message for an analysis that stopped for want of memory or disk. If no class list
/// has been published yet it is read now, in one streaming pass that needs memory for the
/// classes only, so the Histogram has something to show.
#[allow(clippy::too_many_arguments)]
fn stopped_short(
    shortage: Shortage,
    mapping: &Mmap,
    base: &RunReport,
    estimate: &Estimate,
    resources: &Resources,
    cancel: &AtomicBool,
    listed: &Cell<bool>,
    observe: &mut dyn FnMut(Observed),
) -> String {
    let cancelled = || cancel.load(Ordering::Relaxed);
    if !listed.get() {
        observe(Observed::Progress(Progress::new(Stage::Index, None, "Reading the class list")));
        // Generous limits: this pass is all a very large dump gets.
        let limits = ScanLimits { classes: 2_000_000, field_descriptors: 20_000_000, total_name_bytes: 256 << 20, ..ScanLimits::default() };
        match scan_shallow_cancellable(mapping, None, limits, &cancelled) {
            Ok(scan) => {
                let totals = HeapTotals {
                    total_heap_size: scan.summary.total_heap_size,
                    reachable_heap_size: None,
                    instances: scan.summary.total_instances,
                    classes: scan.summary.declared_classes,
                    arrays: scan.summary.total_arrays,
                    gc_roots: scan.summary.total_gc_roots,
                };
                let classes = scan.class_histogram.into_iter().map(|c| (c.class_name, c.instance_count, c.shallow_size));
                observe(Observed::Shallow(shallow_from(base, totals, classes, None)));
            }
            Err(e) => log::info!("The class list could not be read either: {e}"),
        }
    }
    if cancelled() {
        return "Cancelled".to_string();
    }
    let folder = resources.index_dir.parent().unwrap_or(&resources.index_dir).display();
    let mut text = match shortage {
        Shortage::Machine { need, ceiling } => format!(
            "This dump is too large to analyse in full on this computer. It holds {} objects, and working out what keeps them in memory needs about {} of memory; Tenure can use up to {} of this computer's {}. A computer with more memory can open it.",
            count(estimate.instances + estimate.arrays),
            disk::size(need),
            disk::size(ceiling),
            disk::size(resources.physical_memory_bytes),
        ),
        Shortage::Memory { need, available, released } => {
            let tried = match released {
                0 => String::new(),
                1 => " Tenure already closed one older result to make room.".to_string(),
                n => format!(" Tenure already closed {n} older results to make room."),
            };
            format!(
                "There is not enough free memory to analyse this dump right now: it needs about {} and about {} is available.{tried} Close other programs and analyze it again.",
                disk::size(need),
                disk::size(available)
            )
        }
        Shortage::Disk { need, free } => format!(
            "There is not enough free disk space to analyse this dump: its working files need about {} in {folder}, and {} is free there. Free some space on that disk and analyze it again.",
            disk::size(need),
            disk::size(free)
        ),
        Shortage::DiskFull => format!("The disk that holds Tenure's working files ({folder}) is full. Free some space on it and analyze this dump again."),
    };
    if listed.get() {
        text.push_str(if matches!(shortage, Shortage::Machine { .. }) { " The Histogram still" } else { " Until then the Histogram" });
        text.push_str(" lists every class with its instance count and size, without what each one keeps in memory.");
    }
    text
}

fn is_refusal(error: &anyhow::Error) -> bool {
    error.chain().any(|e| e.downcast_ref::<ResourceError>().is_some())
}

#[allow(clippy::too_many_arguments)]
fn build(
    mapping: &Arc<Mmap>,
    base: &RunReport,
    estimate: &Estimate,
    mode: StorageMode,
    storage: &StorageInfo,
    resources: &Resources,
    cancel: &AtomicBool,
    observe: &mut dyn FnMut(Observed),
) -> anyhow::Result<IndexedAnalysisState> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    let mut options = StorageOptions { mode, ..StorageOptions::default() };
    if mode == StorageMode::Disk {
        options.cache_dir = Some(absolute(&resources.index_dir));
    }
    let nodes = (estimate.instances + estimate.arrays + estimate.classes + estimate.roots).max(1);
    let (phase1, phase2, _report) = load_structure_observed(mapping.clone(), &options, cancel, &mut |event| {
        let (stage, fraction, detail) = match event {
            Observation::Records { instances, arrays, classes, roots } => {
                let seen = (instances + arrays + classes + roots) as u64;
                let detail = format!("Indexing objects: {} of {}", count(seen), count(nodes));
                (Stage::Index, Some(0.2 + 0.6 * (seen as f32 / nodes as f32).min(1.0)), detail)
            }
            Observation::Stage("catalog_building") => (Stage::Index, Some(0.85), "Reading class names and object records".into()),
            Observation::Stage("index_verifying") => (Stage::Index, Some(0.2), "Fingerprinting the dump for the disk index".into()),
            Observation::Stage("edges") => (Stage::Edges, Some(0.0), "Indexing references".into()),
            Observation::Stage("index_publishing") => (Stage::Edges, Some(0.8), "Writing the disk index".into()),
            Observation::Stage(_) => return,
            Observation::Shallow { summary, histogram } => {
                observe(Observed::Shallow(shallow_report(base, summary, histogram, storage)));
                (Stage::Index, Some(1.0), "Objects indexed".into())
            }
        };
        observe(Observed::Progress(Progress::new(stage, fraction, detail)));
    })?;
    anyhow::ensure!(!cancelled(), "Analysis cancelled");
    observe(Observed::Progress(Progress::new(Stage::Edges, Some(1.0), "References indexed")));

    // With the index on disk, the arrays of the dominator pass go to disk as well (files in
    // `work`, beside the index), so that no part of the analysis has to fit in free memory.
    let work_dir = (mode == StorageMode::Disk).then(|| absolute(&resources.index_dir.with_file_name("work")));
    // That pass reads and writes its arrays in no particular order. When they are larger than
    // free memory the system pages them in and out, and the step goes from seconds to minutes.
    let paging = work_dir.is_some() && admission_room().is_ok_and(|room| nodes.saturating_mul(DOMINATOR_WORK_BYTES_PER_NODE) > room.free_now);
    let detail = if paging { "Computing retained sizes. This dump is larger than free memory, so this step can take a while" } else { "Computing dominators and retained sizes" };
    observe(Observed::Progress(Progress::new(Stage::Dominators, None, detail)));
    let state = IndexedAnalysisState::from_phases_spilled(phase1, phase2, &cancelled, work_dir.as_deref())?;
    anyhow::ensure!(!cancelled(), "Analysis cancelled");
    observe(Observed::Progress(Progress::new(Stage::Dominators, Some(1.0), "Retained sizes ready")));

    // Waste is lazy in the analyzer; computing it here keeps the first Overview click instant.
    observe(Observed::Progress(Progress::new(Stage::Insights, Some(0.0), "Looking for duplicate strings and empty collections")));
    state.get_waste_analysis();
    anyhow::ensure!(!cancelled(), "Analysis cancelled");
    observe(Observed::Progress(Progress::new(Stage::Insights, Some(1.0), "Suspects and waste ready")));
    Ok(state)
}

fn shallow_report(base: &RunReport, summary: &HeapSummary, histogram: &[ClassHistogramEntry], storage: &StorageInfo) -> RunReport {
    let classes = histogram.iter().map(|c| (c.class_name.clone(), c.instance_count, c.shallow_size));
    shallow_from(base, totals(summary), classes, Some(storage))
}

/// A report with totals and a histogram of shallow sizes (class name, instances, bytes), and
/// nothing that needs the reference graph.
fn shallow_from(base: &RunReport, totals: HeapTotals, classes: impl Iterator<Item = (String, u64, u64)>, storage: Option<&StorageInfo>) -> RunReport {
    let mut report = base.clone();
    // The conversion's synthetic class anchors are not part of the JVM: leave them out of the
    // histogram and the counts. A converted PHD says how many it added; for a dropped HPROF
    // the histogram rows tell.
    let (anchor_rows, mut rows): (Vec<ClassRow>, Vec<ClassRow>) = classes
        .map(|(class_name, instances, shallow)| ClassRow { class_name, instances, shallow, retained: None })
        .partition(|c| is_anchor_name(&c.class_name));
    let anchors = match &base.roots {
        Some(roots) => roots.synthetic_anchors,
        None => anchor_rows.iter().map(|c| c.instances).sum(),
    };
    let anchor_bytes = anchor_rows.iter().map(|c| c.shallow).sum();
    report.totals = Some(HeapTotals { reachable_heap_size: None, ..without_anchors(totals, anchors, anchor_bytes) });
    rows.sort_by(|a, b| b.shallow.cmp(&a.shallow).then_with(|| a.class_name.cmp(&b.class_name)));
    report.histogram = rows;
    report.storage = storage.cloned();
    report.retained_ready = false;
    report
}

/// Totals with `anchors` synthetic anchor classes (and their one root each, and their
/// `bytes`) taken out.
fn without_anchors(mut totals: HeapTotals, anchors: u64, bytes: u64) -> HeapTotals {
    totals.classes = totals.classes.saturating_sub(anchors);
    totals.gc_roots = totals.gc_roots.saturating_sub(anchors);
    totals.total_heap_size = totals.total_heap_size.saturating_sub(bytes);
    totals.reachable_heap_size = totals.reachable_heap_size.map(|r| r.saturating_sub(bytes));
    totals
}

/// The converter's own bookkeeping, taken back out of an instance's field list. A PHD records
/// what an object refers to but not the names of its fields, so the converter writes numbered
/// `phdRefN` slots; those are shown as numbered references, and empty ones are left out. Where
/// a system core supplied the real fields, the `phd2hprof$coreFieldsRead` marker says whether
/// this object's values were read from it; it becomes the detail's flag instead of a field.
fn tidy_fields(fields: Vec<FieldRow>) -> (Vec<FieldRow>, Option<bool>) {
    let mut read = None;
    let mut kept = Vec::with_capacity(fields.len());
    for mut field in fields {
        if field.name == "phd2hprof$coreFieldsRead" {
            read = Some(field.value == "true");
            continue;
        }
        if let Some(slot) = field.name.strip_prefix("phdRef").and_then(|n| n.parse::<usize>().ok()) {
            if field.reference.is_none() {
                continue;
            }
            field.name = format!("#{}", slot + 1);
        }
        kept.push(field);
    }
    (kept, read)
}

/// The holder classes the PHD conversion adds when no GC roots could be recovered:
/// `phd2hprof/SyntheticClassRoots`, then `...$1`, `...$2` (one per 1,024 classes), each a
/// root holding classes in its statics so they stay reachable. A conversion artefact, not
/// part of the user's JVM. Matches the analyzer's spelling (`class phd2hprof.Synthetic...`).
pub(crate) fn is_anchor_name(name: &str) -> bool {
    let name = name.strip_prefix("class ").unwrap_or(name);
    let rest = name.strip_prefix("phd2hprof.SyntheticClassRoots").or_else(|| name.strip_prefix("phd2hprof/SyntheticClassRoots"));
    match rest {
        Some("") => true,
        Some(rest) => rest.strip_prefix('$').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

fn totals(summary: &HeapSummary) -> HeapTotals {
    HeapTotals {
        total_heap_size: summary.total_heap_size,
        reachable_heap_size: Some(summary.reachable_heap_size),
        instances: summary.total_instances,
        classes: summary.total_classes,
        arrays: summary.total_arrays,
        gc_roots: summary.total_gc_roots,
    }
}

/// "1.2 M", "48 k", "312".
fn count(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{} k", n / 1000),
        _ => format!("{:.1} M", n as f64 / 1e6),
    }
}

fn absolute(path: &Path) -> PathBuf {
    // `std::path::absolute` resolves relative and (on Windows) drive-relative paths without
    // touching the file system, and unlike `canonicalize` never returns a `\\?\` path.
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Remove a disk index that will never be used. The analyzer already deletes its unfinished
/// build directory; this takes the (then empty) index root with it.
fn discard(index_dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(index_dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!("Could not remove {}: {e}", index_dir.display());
        }
    }
    // The run directory too, if the index was all it held (a dropped HPROF writes nothing else).
    if let Some(run_dir) = index_dir.parent() {
        let _ = std::fs::remove_dir(run_dir);
    }
}

/// The message the user sees when an analysis goes wrong: what happened and what to do, in
/// Tenure's words (never the analyzer's advice, which names HeapLens and other tools). Running
/// short of memory or disk is not handled here: see [`stopped_short`].
fn readable(error: anyhow::Error, cancel: &AtomicBool, resources: &Resources) -> String {
    if cancel.load(Ordering::Relaxed) {
        return "Cancelled".to_string();
    }
    let folder = resources.index_dir.parent().unwrap_or(&resources.index_dir).display();
    if let Some(io) = error.chain().find_map(|e| e.downcast_ref::<std::io::Error>()) {
        let code = io.raw_os_error();
        // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
        if cfg!(windows) && (io.kind() == std::io::ErrorKind::PermissionDenied || matches!(code, Some(5 | 32 | 33))) {
            return format!(
                "Windows would not let Tenure use one of its working files in {folder} ({io}). Another program, often antivirus or backup software, may have had it open. Run the analysis again; if this keeps happening, exclude that folder from scanning."
            );
        }
    }
    // The analyzer's own advice names tools and settings that are not Tenure's; keep its facts.
    let chain: Vec<String> = error
        .chain()
        .map(|e| e.to_string())
        .filter(|text| !text.contains("HeapLens") && !text.contains("dump editor") && !text.contains("private cache directory"))
        .collect();
    if chain.is_empty() {
        return "The heap analysis stopped. Run it again; if it stops again, the dump may be damaged.".to_string();
    }
    format!("The heap analysis stopped: {}", chain.join(": "))
}

/// A finished analysis over the vendored indexed backend.
struct IndexedModel {
    state: IndexedAnalysisState,
    /// The analysed HPROF, kept mapped for field and text reads.
    mapping: Arc<Mmap>,
    storage: StorageInfo,
    /// Synthetic class anchors (see [`is_anchor_name`]), hidden from every answer.
    anchors: HashSet<u64>,
    anchor_bytes: u64,
}

impl IndexedModel {
    fn new(state: IndexedAnalysisState, mapping: Arc<Mmap>, storage: StorageInfo) -> Self {
        let anchors = state.class_objects(is_anchor_name);
        let anchor_bytes = anchors.iter().map(|a| a.shallow_size).sum();
        IndexedModel { anchors: anchors.iter().map(|a| a.object_id).collect(), anchor_bytes, state, mapping, storage }
    }

    fn is_anchor(&self, object: u64) -> bool {
        !self.anchors.is_empty() && self.anchors.contains(&object)
    }

    fn row(&self, report: &ObjectReport) -> ObjectRow {
        let has_children = self.state.get_object_info(report.object_id).is_some_and(|(_, children, _)| children > 0);
        ObjectRow {
            id: report.object_id,
            node_type: report.node_type.clone(),
            class_name: report.class_name.clone(),
            shallow: report.shallow_size,
            retained: report.retained_size,
            via: report.field_name.clone(),
            has_children,
        }
    }

    /// Rows for a list answer, anchors left out.
    fn rows(&self, reports: &[ObjectReport]) -> Vec<ObjectRow> {
        reports.iter().filter(|r| !self.is_anchor(r.object_id)).take(MAX_ROWS).map(|r| self.row(r)).collect()
    }

    fn missing(object: u64) -> Answer {
        Answer::Error(format!("There is no object 0x{object:x} in this heap."))
    }

    /// The top of the dominator tree. An anchor's children take its place: without the
    /// conversion they would be roots themselves (classes are).
    fn top_level(&self) -> Vec<ObjectReport> {
        let mut top = self.state.get_children(0).unwrap_or_default();
        if !self.anchors.is_empty() {
            let (held, mut rest): (Vec<ObjectReport>, Vec<ObjectReport>) = top.into_iter().partition(|r| self.is_anchor(r.object_id));
            for anchor in held {
                rest.extend(self.state.get_children(anchor.object_id).unwrap_or_default());
            }
            rest.sort_by(|a, b| b.retained_size.cmp(&a.retained_size).then_with(|| a.object_id.cmp(&b.object_id)));
            top = rest;
        }
        top
    }

    /// Leak suspects without the anchors. The analyzer drops a suspect whose dominator parent
    /// is also a suspect, so an anchor (which retains nearly everything) hid every real
    /// top-level suspect below it; those are added back by the analyzer's own rule
    /// (one object retaining more than 10% of the reachable heap), and anything they now
    /// dominate is dropped as the analyzer would.
    fn suspects(&self) -> Vec<Suspect> {
        let state = &self.state;
        let mut seen = HashSet::new();
        let mut suspects: Vec<Suspect> = state
            .get_object_leak_suspects()
            .iter()
            .chain(state.get_leak_suspects())
            .filter(|s| !self.is_anchor(s.object_id) && !is_anchor_name(&s.class_name))
            .filter(|s| s.object_id == 0 || seen.insert(s.object_id))
            .map(suspect)
            .collect();
        if !self.anchors.is_empty() {
            let reachable = state.get_summary().reachable_heap_size;
            let mut added = HashSet::new();
            for anchor in &self.anchors {
                for child in state.get_children(*anchor).unwrap_or_default() {
                    let percent = if reachable == 0 { 0.0 } else { child.retained_size as f64 * 100.0 / reachable as f64 };
                    if percent <= 10.0 || seen.contains(&child.object_id) {
                        continue;
                    }
                    let accumulation = state.accumulation_point(child.object_id);
                    suspects.push(Suspect {
                        class_name: child.class_name.clone(),
                        object_id: Some(child.object_id),
                        retained: child.retained_size,
                        retained_percent: percent,
                        description: format!(
                            "Single {} instance retains {:.1}% of reachable heap ({:.2} MB){}",
                            child.class_name,
                            percent,
                            child.retained_size as f64 / (1024.0 * 1024.0),
                            accumulation.as_ref().map(|a| format!(". Memory accumulates in {a}")).unwrap_or_default()
                        ),
                        accumulation_point: accumulation,
                    });
                    seen.insert(child.object_id);
                    added.insert(child.object_id);
                }
            }
            if !added.is_empty() {
                suspects.retain(|s| match s.object_id {
                    Some(id) if !added.contains(&id) => !state.dominator_parent_of(id).is_some_and(|parent| added.contains(&parent)),
                    _ => true,
                });
            }
        }
        suspects.sort_by_key(|s| std::cmp::Reverse(s.retained));
        suspects
    }

    fn inspect(&self, object: u64) -> Answer {
        if self.is_anchor(object) {
            return Self::missing(object);
        }
        let Some((report, _, _)) = self.state.get_object_info(object) else { return Self::missing(object) };
        let row = self.row(&report);
        let fields: Vec<FieldRow> = if row.node_type == "Instance" {
            self.state
                .inspect_object_bytes(&self.mapping, object)
                .unwrap_or_default()
                .into_iter()
                .take(MAX_FIELDS)
                .map(|f| match f.ref_object_id {
                    Some(id) => FieldRow {
                        name: f.name,
                        type_name: f.ref_summary.map(|s| s.class_name).unwrap_or_else(|| "ref".into()),
                        value: format!("0x{id:x}"),
                        reference: Some(id),
                    },
                    None => FieldRow { name: f.name, type_name: f.field_type, value: f.primitive_value.unwrap_or_default(), reference: None },
                })
                .collect()
        } else {
            // Arrays and classes: what they point at (elements, statics, loader), in record order.
            self.state
                .references(object, MAX_FIELDS)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| !self.is_anchor(r.object_id))
                .enumerate()
                .map(|(i, r)| FieldRow { name: format!("#{}", i + 1), type_name: r.class_name, value: format!("0x{:x}", r.object_id), reference: Some(r.object_id) })
                .collect()
        };
        let text = self.state.text(&self.mapping, object).filter(|t| row.class_name.contains("String") || readable_text(t));
        let (fields, core_fields_read) = tidy_fields(fields);
        Answer::Detail(Box::new(ObjectDetail { row, fields, core_fields_read, array_source: None, text }))
    }

    fn instances(&self, class_name: &str, limit: usize) -> Answer {
        if is_anchor_name(class_name) {
            return Answer::Objects(Vec::new());
        }
        let limit = limit.min(MAX_ROWS);
        let mut found = self.state.largest_instances(class_name, limit);
        // The interface may hand back a name in the other spelling.
        if found.is_empty() && class_name.contains('/') {
            found = self.state.largest_instances(&class_name.replace('/', "."), limit);
        }
        Answer::Objects(self.rows(&found))
    }

    fn heapql(&self, text: &str, page: u64, page_size: u64, cancel: &AtomicBool) -> Answer {
        // Tenure pages count from 0; the analyzer's from 1.
        match hprof_analyzer::heapql::HeapQlEngine::new(&self.state).execute_query_paged_cancellable(text, page.saturating_add(1), page_size, Some(cancel)) {
            Ok(result) => Answer::Table(QueryTable {
                columns: result.columns,
                total_rows: result.total_rows.unwrap_or(result.total_matched),
                rows: result.rows.into_iter().map(|row| row.into_iter().map(cell).collect()).collect(),
            }),
            Err(e) => Answer::Error(format!("HeapQL: {e}")),
        }
    }
}

fn cell(value: serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    }
}

/// A byte or char array is shown as text only when it mostly is text.
fn readable_text(text: &str) -> bool {
    let total = text.chars().count();
    total > 0 && text.chars().filter(|c| !c.is_control() || c.is_whitespace()).count() * 10 >= total * 9
}

fn suspect(s: &LeakSuspect) -> Suspect {
    Suspect {
        class_name: s.class_name.clone(),
        // Class-level suspects aggregate many instances and carry id 0.
        object_id: (s.object_id != 0).then_some(s.object_id),
        retained: s.retained_size,
        retained_percent: s.retained_percentage,
        description: s.description.clone(),
        accumulation_point: s.accumulation_point.clone(),
    }
}

impl HeapModel for IndexedModel {
    fn fill(&self, report: &mut RunReport) {
        let state = &self.state;
        report.totals = Some(without_anchors(totals(state.get_summary()), self.anchors.len() as u64, self.anchor_bytes));
        report.histogram = state
            .get_class_histogram()
            .iter()
            .filter(|c| !is_anchor_name(&c.class_name))
            .map(|c| ClassRow { class_name: c.class_name.clone(), instances: c.instance_count, shallow: c.shallow_size, retained: Some(c.retained_size) })
            .collect();
        report.histogram.sort_by(|a, b| b.retained.cmp(&a.retained).then_with(|| b.shallow.cmp(&a.shallow)).then_with(|| a.class_name.cmp(&b.class_name)));
        report.suspects = self.suspects();
        let waste = state.get_waste_analysis();
        report.waste = Some(WasteSummary {
            total_wasted: waste.total_wasted_bytes,
            duplicate_strings: waste.duplicate_strings.iter().map(|g| WasteRow { label: format!("\"{}\"", g.preview), count: g.count, wasted_bytes: g.wasted_bytes }).collect(),
            empty_collections: waste.empty_collections.iter().map(|g| WasteRow { label: g.class_name.clone(), count: g.count, wasted_bytes: g.wasted_bytes }).collect(),
            over_allocated: waste.over_allocated_collections.iter().map(|g| WasteRow { label: g.class_name.clone(), count: g.count, wasted_bytes: g.wasted_bytes }).collect(),
            boxed_primitives: waste.boxed_primitives.iter().map(|g| WasteRow { label: g.class_name.clone(), count: g.count, wasted_bytes: g.wasted_bytes }).collect(),
        });
        report.storage = Some(self.storage.clone());
    }

    fn answer(&self, query: &Query) -> Answer {
        self.answer_cancellable(query, &AtomicBool::new(false))
    }

    fn answer_cancellable(&self, query: &Query, cancel: &AtomicBool) -> Answer {
        // A malformed index or an analyzer bug must cost one answer, not the query thread.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.answer_inner(query, cancel)))
            .unwrap_or_else(|_| Answer::Error("Tenure hit an internal error while answering that question.".into()))
    }
}

impl IndexedModel {
    fn answer_inner(&self, query: &Query, cancel: &AtomicBool) -> Answer {
        let state = &self.state;
        #[allow(unreachable_patterns)]
        match query {
            Query::LargestDrop { object } => {
                if let Some(id) = object.filter(|id| *id != 0) {
                    if self.is_anchor(id) || state.get_object_info(id).is_none() {
                        return Self::missing(id);
                    }
                }
                let result = state.largest_retained_drop(*object, &self.anchors);
                Answer::RetainedDrop(result.map(|(parent, largest_child_bytes, child_count)| RetainedDrop {
                    parent: self.row(&parent), largest_child_bytes, child_count,
                }))
            }
            Query::Dominated { object: None } => Answer::Objects(self.rows(&self.top_level())),
            Query::Dominated { object: Some(id) } => {
                if *id == 0 {
                    return Answer::Objects(self.rows(&self.top_level()));
                }
                if self.is_anchor(*id) {
                    return Self::missing(*id);
                }
                match state.largest_dominated_children(*id, MAX_ROWS, &self.anchors) {
                    Some(children) => Answer::Objects(self.rows(&children)),
                    None => Self::missing(*id),
                }
            }
            Query::Referrers { object } => {
                if self.is_anchor(*object) || state.get_object_info(*object).is_none() {
                    return Self::missing(*object);
                }
                Answer::Objects(self.rows(&state.get_referrers(*object).unwrap_or_default()))
            }
            Query::RootPath { object } => {
                if self.is_anchor(*object) || state.get_object_info(*object).is_none() {
                    return Self::missing(*object);
                }
                match state.gc_root_path(*object, MAX_PATH_DEPTH) {
                    // The analyzer's super root is a synthetic parent of every root, and an
                    // anchor a converter's stand-in for one; the path starts below them.
                    Some(path) => Answer::Objects(path.iter().filter(|r| r.node_type != "SuperRoot" && !self.is_anchor(r.object_id)).map(|r| self.row(r)).collect()),
                    None => Answer::Error("No GC root reaches this object; it is garbage that had not been collected yet.".into()),
                }
            }
            Query::Inspect { object } => self.inspect(*object),
            Query::Instances { class_name, limit } => self.instances(class_name, *limit),
            Query::HeapQl { text, page, page_size } => self.heapql(text, *page, *page_size, cancel),
            _ => Answer::Error("This version of the engine cannot answer that question.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, value: &str, reference: Option<u64>) -> FieldRow {
        FieldRow { name: name.into(), type_name: "ref".into(), value: value.into(), reference }
    }

    #[test]
    fn converter_fields_become_a_flag_and_numbered_references() {
        // As an ArrayList looks when a system core named its fields: one leftover empty slot.
        let (fields, read) = tidy_fields(vec![
            field("elementData", "0xfd73b220", Some(0xfd73_b220)),
            field("size", "187", None),
            field("phdRef0", "null", None),
            field("phd2hprof$coreFieldsRead", "true", None),
        ]);
        assert_eq!(read, Some(true));
        assert_eq!(fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["elementData", "size"]);

        // From a heap dump alone: only what the object refers to is known.
        let (fields, read) = tidy_fields(vec![field("phdRef0", "0x10", Some(0x10)), field("phdRef1", "null", None), field("phdRef2", "0x20", Some(0x20))]);
        assert_eq!(read, None);
        assert_eq!(fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["#1", "#3"]);

        // A program's own field that merely starts the same way is left alone.
        let (fields, _) = tidy_fields(vec![field("phdRefresh", "1", None), field("phd2hprof$coreFieldsRead", "false", None)]);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "phdRefresh");
    }
}
