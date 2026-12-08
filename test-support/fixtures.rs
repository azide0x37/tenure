use std::path::{Path, PathBuf};

/// Use the workbench corpus when supplied, or the reference cases shipped in the checkout.
pub fn root() -> PathBuf {
    std::env::var_os("TENURE_TEST_FIXTURES").map(PathBuf::from).unwrap_or_else(|| {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let local = repo.join("fixtures");
        if local.is_dir() { local } else { repo.join("test-support/goldens") }
    })
}
