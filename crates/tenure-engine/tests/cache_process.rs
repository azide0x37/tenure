use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tenure_engine::cache;

#[test]
fn child_claim() {
    let Some(root) = std::env::var_os("TENURE_TEST_CLAIM_ROOT") else { return };
    let root = std::path::Path::new(&root);
    let claim = cache::reserve(root, 1, 1, 1).unwrap();
    fs::write(claim.path().join("child-output"), b"child").unwrap();
    fs::write(root.join("ready"), b"ready").unwrap();
    io::stdin().read_to_end(&mut Vec::new()).unwrap();
}

#[test]
fn independent_processes_reserve_and_release_the_same_event() {
    let root = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_claim"])
        .env("TENURE_TEST_CLAIM_ROOT", root.path())
        .stdin(Stdio::piped())
        .spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !root.path().join("ready").exists() {
        assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let first = root.path().join("i1-r1-j1");
    let second = cache::reserve(root.path(), 1, 1, 1).unwrap();
    assert_ne!(first, second.path());
    fs::write(second.path().join("parent-output"), b"parent").unwrap();
    assert_eq!(cache::claim(&first).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
    assert!(cache::prune(root.path(), 0, &HashSet::new()).unwrap().removed.is_empty());

    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(cache::prune(root.path(), 0, &HashSet::new()).unwrap().removed, [first]);
    assert_eq!(fs::read(second.path().join("parent-output")).unwrap(), b"parent");
}
