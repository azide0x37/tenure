use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::RootMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

/// User settings, stored as TOML. Every field has a default so old files keep loading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The folder being watched. `None` shows the empty state.
    pub watch_dir: Option<PathBuf>,
    /// How many directory levels below `watch_dir` are watched.
    pub watch_depth: u8,
    /// Start a run when a newly arrived event settles.
    pub autostart: bool,
    /// Quiet time after the last member joins before an event counts as settled.
    pub settle_ms: u64,
    /// Re-run a finished event when another companion turns up.
    pub rerun_on_new_evidence: bool,
    pub roots: RootMode,
    /// Upper bound for the conversion cache, in GiB.
    pub cache_cap_gib: u32,
    pub theme: ThemeChoice,
    /// `None` follows the Windows "Show animations" setting.
    pub reduce_motion: Option<bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            watch_dir: None,
            watch_depth: 3,
            autostart: true,
            settle_ms: 3000,
            rerun_on_new_evidence: true,
            roots: RootMode::default(),
            cache_cap_gib: 30,
            theme: ThemeChoice::default(),
            reduce_motion: None,
        }
    }
}
