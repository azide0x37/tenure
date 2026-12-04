//! The vocabulary every other Tenure crate speaks.
//!
//! This crate is pure: no file I/O, no threads, no clocks. Callers pass in what they observed
//! (`FileIdentity`) and when (`Millis`), and get decisions back. That keeps the association
//! rules — the part of Tenure that must never be wrong silently — fully unit-testable.

pub mod associate;
pub mod identity;
pub mod instance;
pub mod kind;
pub mod report;
pub mod run;
pub mod settings;
pub mod stamp;

pub use associate::{group, Confirmations, Grade, Grouping, Member, Role, NEAR_WINDOW_SECS};
pub use identity::{Arrival, Completeness, FileIdentity};
pub use instance::{Associator, InstanceEvent, InstanceId, InstanceView, Phase};
pub use kind::DumpKind;
pub use run::{JobId, Progress, RootMode, RunInputs, RunOptions, RunRequest, Stage};
pub use settings::Settings;
pub use stamp::Stamp;

/// Milliseconds on a monotonic clock chosen by the caller. Only differences matter.
pub type Millis = u64;
