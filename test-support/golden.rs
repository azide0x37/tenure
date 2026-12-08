#[path = "fixtures.rs"]
mod fixtures;

pub fn required(relative: &str) -> std::path::PathBuf {
    let path = fixtures::root().join(relative);
    assert!(path.is_file(), "missing golden fixture: {} (fixture root can be set with TENURE_TEST_FIXTURES)", path.display());
    path
}
