//! What a run produces, in the shape the interface draws.
//!
//! These types are the contract between `tenure-engine` (which fills them from the capture
//! pipeline and the vendored analyzer) and `tenure-app` (which only reads them). They are plain
//! data so a report can be cloned to the UI thread, cached, or written to disk.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::RootMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tone {
    Neutral,
    Good,
    Warning,
    Error,
}

/// One paragraph of evidence about an input: how it was matched and what it contributed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceCard {
    pub title: String,
    pub detail: String,
    pub tone: Tone,
}

/// Facts read from the PHD header and the catalog pass.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SourceSummary {
    pub name: String,
    pub phd_version: u32,
    pub pointer_bytes: u8,
    pub build: String,
    pub records: u64,
    pub classes: u64,
    pub instances: u64,
    pub object_arrays: u64,
    pub primitive_arrays: u64,
    /// Bytes of primitive array content the PHD does not carry (zero-filled unless recovered).
    pub placeholder_bytes: u64,
    pub synthesized_array_classes: u64,
    pub anchors: u64,
}

/// How much of the heap's content came from a matched core rather than the PHD projection.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Coverage {
    pub primitive_arrays: u64,
    pub primitive_bytes: u64,
    pub object_arrays: u64,
    pub array_fallbacks: u64,
    pub empty_arrays: u64,
    pub named_objects: u64,
    pub field_fallbacks: u64,
    pub instance_field_declarations: u64,
    pub static_values: u64,
    pub loader_links: u64,
    /// Path of the array fallback CSV, when any array fell back to the PHD projection.
    pub fallback_csv: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RootSummary {
    pub mode: RootMode,
    pub thread_roots: u64,
    pub vm_thread_roots: u64,
    pub jni_globals: u64,
    pub permanent_classes: u64,
    pub synthetic_anchors: u64,
    pub stack_frames: u64,
    pub omitted_frames: u64,
}

impl RootSummary {
    pub fn recovered(&self) -> u64 {
        self.thread_roots + self.vm_thread_roots + self.jni_globals + self.permanent_classes
    }
}

/// Result of the independent HPROF read-back.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Validation {
    pub bytes: u64,
    pub id_bytes: u8,
    pub version: String,
    pub classes: u64,
    pub instances: u64,
    pub object_arrays: u64,
    pub primitive_arrays: u64,
    pub roots: u64,
    pub segments: u64,
    pub missing_roots: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ThreadRow {
    pub name: String,
    pub state: String,
    /// `java/lang/Thread` object address, hex, when the javacore records one.
    pub object_id: Option<u64>,
    /// The address resolved to a PHD Thread instance and became a GC root.
    pub joined: bool,
    pub frames: Vec<String>,
    /// Name from the Snap trace for the same VM thread, when both are present.
    pub snap_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct JavacoreSummary {
    pub name: String,
    pub date: String,
    pub event: String,
    pub build: String,
    pub encoding: String,
    pub threads: Vec<ThreadRow>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SnapSummary {
    pub name: String,
    pub build: String,
    pub formatted: bool,
    pub buffers: u64,
    /// (VM thread id, name)
    pub threads: Vec<(String, String)>,
    /// First lines of a formatted trace.
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HeapTotals {
    pub total_heap_size: u64,
    /// `None` until retained sizes are computed.
    pub reachable_heap_size: Option<u64>,
    pub instances: u64,
    pub classes: u64,
    pub arrays: u64,
    pub gc_roots: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ClassRow {
    pub class_name: String,
    pub instances: u64,
    pub shallow: u64,
    /// `None` while only the shallow pass has finished.
    pub retained: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Suspect {
    pub class_name: String,
    pub object_id: Option<u64>,
    pub retained: u64,
    pub retained_percent: f64,
    pub description: String,
    pub accumulation_point: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WasteRow {
    pub label: String,
    pub count: u64,
    pub wasted_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WasteSummary {
    pub total_wasted: u64,
    pub duplicate_strings: Vec<WasteRow>,
    pub empty_collections: Vec<WasteRow>,
    pub over_allocated: Vec<WasteRow>,
    pub boxed_primitives: Vec<WasteRow>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StorageInfo {
    /// "memory" or "disk".
    pub mode: String,
    /// The engine's estimate that led to the choice, in bytes.
    pub estimated_index_bytes: u64,
    pub physical_memory_bytes: u64,
}

/// One object as it appears in a list: dominator children, referrers, a root path.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ObjectRow {
    pub id: u64,
    /// "Instance", "Array", "Class", "Root".
    pub node_type: String,
    pub class_name: String,
    pub shallow: u64,
    pub retained: u64,
    /// The field or array slot that leads here, when the list is a set of references.
    pub via: Option<String>,
    pub has_children: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FieldRow {
    pub name: String,
    pub type_name: String,
    pub value: String,
    /// Set when the value is a reference that can be followed.
    pub reference: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ObjectDetail {
    pub row: ObjectRow,
    pub fields: Vec<FieldRow>,
    /// Whether named values were read from core memory for this object.
    pub core_fields_read: Option<bool>,
    /// For arrays recovered from a core: where the contents came from.
    pub array_source: Option<String>,
    /// Decoded text for `char[]` / `byte[]` / `String`, when available.
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct QueryTable {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub total_rows: u64,
}

/// Everything known about one run. Fields fill in as stages complete; the interface renders
/// whatever is present and shows progress for the rest.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RunReport {
    pub source: Option<SourceSummary>,
    pub evidence: Vec<EvidenceCard>,
    pub coverage: Option<Coverage>,
    pub roots: Option<RootSummary>,
    pub validation: Option<Validation>,
    pub javacore: Option<JavacoreSummary>,
    pub snap: Option<SnapSummary>,
    pub totals: Option<HeapTotals>,
    /// Sorted by retained size when available, else by shallow size.
    pub histogram: Vec<ClassRow>,
    pub suspects: Vec<Suspect>,
    pub waste: Option<WasteSummary>,
    pub storage: Option<StorageInfo>,
    /// The HPROF the analysis ran on (generated, or the dropped file itself).
    pub hprof: Option<PathBuf>,
    /// Retained sizes, dominators and suspects are final.
    pub retained_ready: bool,
    pub elapsed_ms: u64,
}
