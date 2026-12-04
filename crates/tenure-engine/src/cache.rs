//! Keeps the run cache under its cap.
//!
//! Every run writes into its own directory under `EngineConfig::cache_dir` (the generated
//! HPROF, unwrapped members, a disk-backed index). Those directories are the unit of eviction:
//! when their total exceeds the cap, the least recently used go first. Directories of runs that
//! are running or still loaded are never touched — their files are mapped and being read.
//! Anything else in the cache directory (the analyzer's admission records, files another part
//! of Tenure keeps there) is left alone.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What one prune did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pruned {
    pub removed: Vec<PathBuf>,
    pub freed_bytes: u64,
    /// Bytes still held by run directories afterwards (protected ones included).
    pub remaining_bytes: u64,
}

/// Name of the directory one run works in: `i<instance>-r<revision>-j<job>`.
pub fn run_dir_name(instance: u64, revision: u32, job: u64) -> String {
    format!("i{instance}-r{revision}-j{job}")
}

/// True for names produced by [`run_dir_name`]; only those are ever evicted.
pub fn is_run_dir_name(name: &str) -> bool {
    let mut parts = name.split('-');
    let well_formed = |part: Option<&str>, prefix: char| part.and_then(|p| p.strip_prefix(prefix)).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    well_formed(parts.next(), 'i') && well_formed(parts.next(), 'r') && well_formed(parts.next(), 'j') && parts.next().is_none()
}

/// Remove least recently used run directories until the rest fit in `cap_bytes`.
/// `protected` holds the directories of runs that are running or loaded.
pub fn prune(cache_dir: &Path, cap_bytes: u64, protected: &HashSet<PathBuf>) -> io::Result<Pruned> {
    let entries = match fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Pruned::default()),
        Err(e) => return Err(e),
    };
    let mut runs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir || !entry.file_name().to_str().is_some_and(is_run_dir_name) {
            continue;
        }
        let (bytes, used) = usage(&path);
        runs.push((used, bytes, path));
    }
    let mut total: u64 = runs.iter().map(|r| r.1).sum();
    let mut pruned = Pruned::default();
    runs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (_, bytes, path) in runs {
        if total <= cap_bytes {
            break;
        }
        if protected.contains(&path) {
            continue;
        }
        match fs::remove_dir_all(&path) {
            Ok(()) => {
                total = total.saturating_sub(bytes);
                pruned.freed_bytes += bytes;
                pruned.removed.push(path);
            }
            // A file still open elsewhere (Windows refuses to delete it). Try again next time.
            Err(e) => log::warn!("Could not remove cached run {}: {e}", path.display()),
        }
    }
    pruned.remaining_bytes = total;
    Ok(pruned)
}

/// Bytes on disk and the latest modification time anywhere in the tree. Generated HPROFs
/// are sparse, so allocated blocks are counted where the platform reports them.
fn usage(dir: &Path) -> (u64, SystemTime) {
    let mut bytes = 0;
    let mut latest = fs::metadata(dir).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if let Ok(modified) = meta.modified() {
                latest = latest.max(modified);
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                bytes += allocated(&meta);
            }
        }
    }
    (bytes, latest)
}

#[cfg(unix)]
fn allocated(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn allocated(meta: &fs::Metadata) -> u64 {
    meta.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn run(root: &Path, name: &str, bytes: usize, age_secs: u64) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(dir.join("index")).unwrap();
        let file = dir.join("index").join("data.bin");
        fs::write(&file, vec![7u8; bytes]).unwrap();
        let when = SystemTime::now() - Duration::from_secs(age_secs);
        fs::File::options().write(true).open(&file).unwrap().set_modified(when).unwrap();
        for d in [dir.join("index"), dir.clone()] {
            fs::File::open(&d).ok().and_then(|f| f.set_modified(when).ok());
        }
        dir
    }

    #[test]
    fn run_directory_names_round_trip() {
        assert!(is_run_dir_name(&run_dir_name(3, 1, 12)));
        for name in ["resources", "i1-r2", "i1-r2-j", "ix-r1-j1", "i1-r1-j1-x", "j1-r1-i1"] {
            assert!(!is_run_dir_name(name), "{name}");
        }
    }

    #[test]
    fn oldest_unprotected_runs_go_first_and_other_files_stay() {
        let root = tempfile::tempdir().unwrap();
        let old = run(root.path(), "i1-r1-j1", 64 * 1024, 3000);
        let loaded = run(root.path(), "i2-r1-j2", 64 * 1024, 2000);
        let middle = run(root.path(), "i3-r1-j3", 64 * 1024, 1000);
        let fresh = run(root.path(), "i4-r1-j4", 64 * 1024, 0);
        fs::create_dir_all(root.path().join("resources")).unwrap();
        fs::write(root.path().join("resources").join("lease"), vec![0u8; 512 * 1024]).unwrap();

        let protected: HashSet<PathBuf> = [loaded.clone()].into();
        let pruned = prune(root.path(), 150 * 1024, &protected).unwrap();
        assert_eq!(pruned.removed, vec![old.clone(), middle.clone()]);
        assert!(!old.exists() && !middle.exists());
        assert!(loaded.exists() && fresh.exists() && root.path().join("resources").exists());
        assert!(pruned.remaining_bytes <= 150 * 1024);

        // Under the cap: nothing more goes.
        assert!(prune(root.path(), 150 * 1024, &HashSet::new()).unwrap().removed.is_empty());
        // A missing cache directory is not an error.
        assert_eq!(prune(&root.path().join("absent"), 0, &HashSet::new()).unwrap(), Pruned::default());
    }
}
