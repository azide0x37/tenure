//! What a run is asked to do and how it reports progress.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::instance::InstanceId;
use crate::DumpKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JobId(pub u64);

/// Which GC roots the generated HPROF carries. Both choices change retained sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RootMode {
    /// Recovered roots plus synthetic anchors that keep every class reachable. Nothing is lost.
    #[default]
    SyntheticAnchors,
    /// Only roots found in the companions. Paths are evidence-backed; missing root categories
    /// can leave live objects unreachable. Falls back to anchors when no real root was found.
    RecoveredOnly,
}

/// A companion the run may use, with the terms of its link to the heap dump.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Companion {
    pub path: PathBuf,
    /// The user confirmed the pair (the workbench's "same event" checkbox).
    pub stated: bool,
    /// Largest capture-time distance the associator accepted for this link, in seconds:
    /// 0 for an exact javacore/Snap match, 15 for a core or a lone near match.
    pub tolerance_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunInputs {
    pub heap: PathBuf,
    /// `Phd` runs the capture pipeline first; `Hprof` goes straight to analysis.
    pub heap_kind: DumpKind,
    pub javacore: Option<Companion>,
    pub snap: Option<Companion>,
    pub core: Option<Companion>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RunOptions {
    pub roots: RootMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRequest {
    pub instance: InstanceId,
    /// The instance revision these inputs were taken from. A result for an older revision is
    /// still shown, marked as superseded, until the newer run lands.
    pub revision: u32,
    pub inputs: RunInputs,
    pub options: RunOptions,
}

/// The fixed stages of a run, in order. See DESIGN.md §5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Stage {
    Queued,
    /// Decompressing or extracting capture containers.
    Unwrap,
    /// PHD header, companions, and the catalog pass over every record.
    Read,
    /// Javacore threads and loaders; VM thread list and JNI globals.
    Join,
    /// Field layouts, statics and arrays from a matched core.
    Recover,
    /// Writing the HPROF.
    Write,
    /// Independent read-back of the finished HPROF.
    Check,
    /// HeapLens phase 1: records and shallow sizes.
    Index,
    /// HeapLens phase 2: references.
    Edges,
    /// Dominator tree and retained sizes.
    Dominators,
    /// Leak suspects and waste.
    Insights,
    Done,
}

impl Stage {
    /// Stages shown as steps in the progress strip.
    pub const STEPS: [Stage; 10] = [
        Stage::Unwrap,
        Stage::Read,
        Stage::Join,
        Stage::Recover,
        Stage::Write,
        Stage::Check,
        Stage::Index,
        Stage::Edges,
        Stage::Dominators,
        Stage::Insights,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Stage::Queued => "Queued",
            Stage::Unwrap => "Opening containers",
            Stage::Read => "Reading the heap dump",
            Stage::Join => "Joining companions",
            Stage::Recover => "Recovering values from the core",
            Stage::Write => "Writing HPROF",
            Stage::Check => "Checking HPROF structure",
            Stage::Index => "Indexing objects",
            Stage::Edges => "Indexing references",
            Stage::Dominators => "Computing retained sizes",
            Stage::Insights => "Finding suspects",
            Stage::Done => "Done",
        }
    }

    /// Rough share of total run time, used to turn stage progress into one overall fraction.
    /// Measured on the IBM Java 8 Liberty capture; only the proportions matter.
    pub fn weight(self) -> f32 {
        match self {
            Stage::Queued | Stage::Done => 0.0,
            Stage::Unwrap => 0.03,
            Stage::Read => 0.12,
            Stage::Join => 0.02,
            Stage::Recover => 0.08,
            Stage::Write => 0.20,
            Stage::Check => 0.07,
            Stage::Index => 0.16,
            Stage::Edges => 0.12,
            Stage::Dominators => 0.14,
            Stage::Insights => 0.06,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub stage: Stage,
    /// 0..=1 within the stage, when the stage can measure itself.
    pub fraction: Option<f32>,
    /// One line for the status text, e.g. "Indexing PHD classes and objects".
    pub detail: String,
}

impl Progress {
    pub fn new(stage: Stage, fraction: Option<f32>, detail: impl Into<String>) -> Self {
        Progress { stage, fraction: fraction.map(|f| f.clamp(0.0, 1.0)), detail: detail.into() }
    }

    /// Overall completion 0..=1 across all stages.
    pub fn overall(&self) -> f32 {
        let total: f32 = Stage::STEPS.iter().map(|s| s.weight()).sum();
        let mut done = 0.0;
        for s in Stage::STEPS {
            if s < self.stage {
                done += s.weight();
            } else if s == self.stage {
                done += s.weight() * self.fraction.unwrap_or(0.0);
            }
        }
        if self.stage == Stage::Done {
            return 1.0;
        }
        (done / total).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overall_progress_is_monotonic() {
        let mut last = -1.0f32;
        for stage in Stage::STEPS {
            for f in [0.0, 0.5, 1.0] {
                let p = Progress::new(stage, Some(f), "").overall();
                assert!(p >= last, "{stage:?} {f}");
                last = p;
            }
        }
        assert!((last - 1.0).abs() < 1e-4);
        assert_eq!(Progress::new(Stage::Done, None, "").overall(), 1.0);
    }
}
