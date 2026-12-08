//! Byte-level readers for IBM Java / OpenJ9 diagnostic files, and the PHD → HPROF conversion.
//!
//! Every reader here is a port of the PHD Workbench (`work/browser-src/*.js`), which was
//! verified against a public IBM Java 8 capture. DESIGN.md §1 maps each module to its source.
//! Behaviour, limits and error wording are kept; only the I/O model changes — the workbench
//! paged through `FileReaderSync` in 1 MiB windows, here every file is memory-mapped and read
//! as a slice.
//!
//! Three entry points serve the rest of Tenure:
//!
//! - [`sniff`] — what is this file, judged by its bytes.
//! - [`probe`] — a [`FileIdentity`](tenure_core::FileIdentity) from bounded reads, for the watcher.
//! - [`convert`] — the full run: unwrap, read, join, recover, write HPROF, check.
//!
//! Nothing in this crate starts a thread or touches the UI.

pub mod catalog;
pub mod containers;
pub mod convert;
pub mod ddr;
pub mod fields;
pub mod hprof;
pub mod javacore;
pub mod join;
pub mod phd;
pub mod snap;
pub mod sparse;
pub mod syscore;
pub mod validate;
pub mod error;
pub mod input;
pub mod snapshot;
pub mod probe;
pub mod sniff;
pub mod space;
pub mod text;

pub use convert::{convert, Conversion, ConvertRequest, Observer};
pub use error::{CaptureError, Result};
pub use input::Input;
pub use probe::probe;
pub use probe::probe_all;
pub use sniff::{sniff, SigKind, Signature};
