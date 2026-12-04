//! Stage 7: the heap analysis itself.
//!
//! Runs the vendored HeapLens indexed backend (`vendor/hprof-analyzer`) in process: map the
//! HPROF, price the index, choose memory or disk storage (DESIGN.md §5), build the structure
//! with the run's cancel flag, then the dominator tree, suspects and waste. The result is
//! wrapped as a [`HeapModel`] that the query thread can ask from then on.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hprof_analyzer::indexed::estimate::{estimate, Estimate};
use hprof_analyzer::indexed::progress::Observation;
use hprof_analyzer::indexed::storage::{load_structure_observed, ResourceError, StorageMode, StorageOptions};
use hprof_analyzer::indexed::{HeapAnalysis, IndexedAnalysisState};
use hprof_analyzer::{ClassHistogramEntry, HeapSummary, LeakSuspect, ObjectReport};
use memmap2::Mmap;
use tenure_core::report::*;
use tenure_core::{Progress, Stage};

use crate::model::{Answer, HeapModel, Query};

/// What the analyzer reports while it works.
pub enum Observed {
    Progress(Progress),
    /// Phase 1 finished: totals and the shallow histogram are in the report.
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
    let cancelled = || cancel.load(Ordering::Relaxed);
    let file = File::open(hprof).map_err(|e| format!("Could not open {}: {e}", hprof.display()))?;
    // SAFETY: the HPROF is Tenure's own output in the run cache, or a dump the user dropped;
    // neither is written while the analysis runs (the watcher only hands over stable files).
    let mapping = Arc::new(unsafe { Mmap::map(&file) }.map_err(|e| format!("Could not map {}: {e}", hprof.display()))?);

    let progress = |stage, fraction: Option<f32>, detail: &str| Observed::Progress(Progress::new(stage, fraction, detail));
    observe(progress(Stage::Index, Some(0.0), "Counting records to size the index"));
    let estimate = estimate(&mapping, StorageOptions::default().edge_buffer_bytes, cancel, &mut |f| {
        observe(progress(Stage::Index, Some(0.2 * f), "Counting records to size the index"));
    })
    .map_err(|e| readable(e, cancel))?;

    let mut mode = if estimate.memory_bytes <= resources.physical_memory_bytes / 2 { StorageMode::Memory } else { StorageMode::Disk };
    let outcome = loop {
        let storage = StorageInfo {
            mode: mode.name().to_string(),
            estimated_index_bytes: if mode == StorageMode::Memory { estimate.memory_bytes } else { estimate.disk_bytes },
            physical_memory_bytes: resources.physical_memory_bytes,
        };
        match build(&mapping, base, &estimate, mode, &storage, resources, cancel, observe) {
            // The analyzer also checks what is free right now. When memory storage fits the
            // machine but not this moment, use the disk index rather than fail.
            Err(e) if mode == StorageMode::Memory && !cancelled() && e.downcast_ref::<ResourceError>().is_some() => {
                log::info!("Memory storage refused ({e}); using the disk index");
                mode = StorageMode::Disk;
            }
            other => break other.map(|state| (state, storage)),
        }
    };
    let (state, storage) = match outcome {
        Ok(done) => done,
        Err(e) => {
            if mode == StorageMode::Disk {
                discard(&resources.index_dir);
            }
            return Err(readable(e, cancel));
        }
    };
    Ok(Arc::new(IndexedModel { state, mapping, storage }))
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

    observe(Observed::Progress(Progress::new(Stage::Dominators, None, "Computing dominators and retained sizes")));
    let state = IndexedAnalysisState::from_phases_cancellable(phase1, phase2, &cancelled)?;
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
    let mut report = base.clone();
    report.totals = Some(HeapTotals { reachable_heap_size: None, ..totals(summary) });
    let mut rows: Vec<ClassRow> = histogram.iter().map(|c| ClassRow { class_name: c.class_name.clone(), instances: c.instance_count, shallow: c.shallow_size, retained: None }).collect();
    rows.sort_by(|a, b| b.shallow.cmp(&a.shallow).then_with(|| a.class_name.cmp(&b.class_name)));
    report.histogram = rows;
    report.storage = Some(storage.clone());
    report.retained_ready = false;
    report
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
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
    }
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

fn readable(error: anyhow::Error, cancel: &AtomicBool) -> String {
    if cancel.load(Ordering::Relaxed) {
        return "Cancelled".to_string();
    }
    if let Some(e) = error.downcast_ref::<ResourceError>() {
        return format!("There is not enough free memory to analyse this dump (it needs about {} MiB, {} MiB is available). Close other applications and run it again.", e.required_mib, e.available_mib);
    }
    let chain: Vec<String> = error.chain().map(|e| e.to_string()).collect();
    format!("The heap analysis stopped: {}", chain.join(": "))
}

/// A finished analysis over the vendored indexed backend.
struct IndexedModel {
    state: IndexedAnalysisState,
    /// The analysed HPROF, kept mapped for field and text reads.
    mapping: Arc<Mmap>,
    storage: StorageInfo,
}

impl IndexedModel {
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

    fn rows(&self, reports: &[ObjectReport]) -> Vec<ObjectRow> {
        reports.iter().take(MAX_ROWS).map(|r| self.row(r)).collect()
    }

    fn missing(object: u64) -> Answer {
        Answer::Error(format!("There is no object 0x{object:x} in this heap."))
    }

    fn inspect(&self, object: u64) -> Answer {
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
                .enumerate()
                .map(|(i, r)| FieldRow { name: format!("#{}", i + 1), type_name: r.class_name, value: format!("0x{:x}", r.object_id), reference: Some(r.object_id) })
                .collect()
        };
        let text = self.state.text(&self.mapping, object).filter(|t| row.class_name.contains("String") || readable_text(t));
        Answer::Detail(Box::new(ObjectDetail { row, fields, core_fields_read: None, array_source: None, text }))
    }

    fn instances(&self, class_name: &str, limit: usize) -> Answer {
        let limit = limit.min(MAX_ROWS);
        let mut found = self.state.largest_instances(class_name, limit);
        // The interface may hand back a name in the other spelling.
        if found.is_empty() && class_name.contains('/') {
            found = self.state.largest_instances(&class_name.replace('/', "."), limit);
        }
        Answer::Objects(self.rows(&found))
    }

    fn heapql(&self, text: &str, page: u64, page_size: u64) -> Answer {
        // Tenure pages count from 0; the analyzer's from 1.
        match self.state.execute_query_paged(text, page.saturating_add(1), page_size) {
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
        report.totals = Some(totals(state.get_summary()));
        report.histogram = state
            .get_class_histogram()
            .iter()
            .map(|c| ClassRow { class_name: c.class_name.clone(), instances: c.instance_count, shallow: c.shallow_size, retained: Some(c.retained_size) })
            .collect();
        report.histogram.sort_by(|a, b| b.retained.cmp(&a.retained).then_with(|| b.shallow.cmp(&a.shallow)).then_with(|| a.class_name.cmp(&b.class_name)));
        let mut suspects: Vec<Suspect> = state.get_object_leak_suspects().iter().chain(state.get_leak_suspects()).map(suspect).collect();
        suspects.sort_by(|a, b| b.retained.cmp(&a.retained));
        report.suspects = suspects;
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
        // A malformed index or an analyzer bug must cost one answer, not the query thread.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.answer_inner(query)))
            .unwrap_or_else(|_| Answer::Error("Tenure hit an internal error while answering that question.".into()))
    }
}

impl IndexedModel {
    fn answer_inner(&self, query: &Query) -> Answer {
        let state = &self.state;
        #[allow(unreachable_patterns)]
        match query {
            Query::Dominated { object } => {
                let id = object.unwrap_or(0);
                if id != 0 && state.get_object_info(id).is_none() {
                    return Self::missing(id);
                }
                Answer::Objects(self.rows(&state.get_children(id).unwrap_or_default()))
            }
            Query::Referrers { object } => {
                if state.get_object_info(*object).is_none() {
                    return Self::missing(*object);
                }
                Answer::Objects(self.rows(&state.get_referrers(*object).unwrap_or_default()))
            }
            Query::RootPath { object } => {
                if state.get_object_info(*object).is_none() {
                    return Self::missing(*object);
                }
                match state.gc_root_path(*object, MAX_PATH_DEPTH) {
                    // The analyzer's super root is a synthetic parent of every root; leave it out.
                    Some(path) => Answer::Objects(path.iter().filter(|r| r.node_type != "SuperRoot").map(|r| self.row(r)).collect()),
                    None => Answer::Error("No GC root reaches this object; it is garbage that had not been collected yet.".into()),
                }
            }
            Query::Inspect { object } => self.inspect(*object),
            Query::Instances { class_name, limit } => self.instances(class_name, *limit),
            Query::HeapQl { text, page, page_size } => self.heapql(text, *page, *page_size),
            _ => Answer::Error("This version of the engine cannot answer that question.".into()),
        }
    }
}
