use std::path::{Path, PathBuf};

/// Location of the optional workbench validation corpus.
pub fn root() -> PathBuf {
    std::env::var_os("TENURE_TEST_FIXTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures"))
}
