use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{DumpKind, Millis, Stamp};

/// How a file came to Tenure's attention. Autostart applies to arrivals only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arrival {
    /// Already in the folder when watching began.
    Existing,
    /// Appeared (or was dropped on the window) while Tenure was running.
    /// Files that became stable close together in one directory share a `batch`.
    Arrived { batch: u64, at: Millis },
}

/// Result of the cheap end-of-file check done at intake.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Completeness {
    /// The format has no cheap completeness test, or it was not run.
    #[default]
    Unknown,
    Complete,
    /// The file is stable but ends early. The text says what is missing.
    Truncated(String),
}

/// Everything known about one stable file before a run starts.
///
/// Built by `tenure-capture::probe` from bounded reads (first 256 KiB plus the tail); the
/// expensive facts — a core's JVM PID from J9RAS, for instance — are found during the run and
/// re-checked there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub path: PathBuf,
    pub size: u64,
    /// Last-modified time, milliseconds since the Unix epoch.
    pub modified: i64,
    pub kind: DumpKind,
    /// Outer wrappers that were peeked through, outermost first: `"gzip"`, `"ZIP"`, `"tar"`.
    pub containers: Vec<String>,
    /// Stamp parsed from this file's own name.
    pub external: Option<Stamp>,
    /// Stamp recorded inside the file (a javacore's `1TIFILENAME`).
    pub internal: Option<Stamp>,
    /// Process ID recorded inside the file (`1CIPROCESSID`, ELF process note).
    pub pid: Option<u32>,
    /// JVM build string (`1CIJAVAVERSION`, PHD header, Snap service level).
    pub build: Option<String>,
    /// Pointer width in bytes, 4 or 8.
    pub pointer_bytes: Option<u8>,
    /// What triggered the dump, in the JVM's words (`1TISIGINFO`).
    pub event: Option<String>,
    /// Capture time as the file states it (`1TIDATETIME`), for display.
    pub capture_text: Option<String>,
    pub completeness: Completeness,
    pub arrival: Arrival,
}

impl FileIdentity {
    /// A minimal identity from a path alone. Probing fills in the rest.
    pub fn new(path: impl Into<PathBuf>, kind: DumpKind, arrival: Arrival) -> Self {
        let path = path.into();
        let external = Stamp::parse(&path.to_string_lossy());
        FileIdentity {
            path,
            size: 0,
            modified: 0,
            kind,
            containers: Vec::new(),
            external,
            internal: None,
            pid: None,
            build: None,
            pointer_bytes: None,
            event: None,
            capture_text: None,
            completeness: Completeness::Unknown,
            arrival,
        }
    }

    pub fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// The stamp to compare with other files: the embedded one wins over the filename.
    pub fn effective_stamp(&self) -> Option<Stamp> {
        self.internal.or(self.external)
    }

    /// Best-known process ID.
    pub fn effective_pid(&self) -> Option<u32> {
        self.pid.or(self.effective_stamp().map(|s| s.pid))
    }

    /// A file whose name and contents disagree about which event it belongs to.
    /// Port of the first test in `association()`.
    pub fn self_conflict(&self) -> bool {
        match (self.external, self.internal) {
            (Some(e), Some(i)) => e.pid != i.pid || e.distance(&i) > crate::NEAR_WINDOW_SECS,
            _ => false,
        }
    }

    pub fn batch(&self) -> Option<u64> {
        match self.arrival {
            Arrival::Arrived { batch, .. } => Some(batch),
            Arrival::Existing => None,
        }
    }

    pub fn arrived(&self) -> bool {
        matches!(self.arrival, Arrival::Arrived { .. })
    }
}
