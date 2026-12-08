//! Keeps the run cache under its cap.
//!
//! Every run writes into its own directory under `EngineConfig::cache_dir` (the generated
//! HPROF, unwrapped members, a disk-backed index). Those directories are the unit of eviction:
//! when their total exceeds the cap, the least recently used go first. Directories of runs that
//! are running or still loaded are never touched — their files are mapped and being read.
//! Anything else in the cache directory (the analyzer's admission records, files another part
//! of Tenure keeps there) is left alone.
//!
//! A run directory in use is claimed: [`reserve`] keeps a locked `.in-use` file in it for as
//! long as the run or its loaded result lives, so pruning skips it even when the run belongs
//! to another Tenure process. The lock is the operating system's, so a crashed process leaves
//! nothing claimed. Unclaimed directories are first renamed aside (`<name>.deleting`) and only
//! then deleted: Windows refuses that rename while a file below is open (an antivirus scan,
//! say), so such a directory is skipped whole instead of being half deleted. Whatever could not
//! be deleted after the rename is retried by the next prune.

use std::collections::HashSet;
use std::fs::{self, File, TryLockError};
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

/// Suffix of a run directory that is being deleted.
const DELETING: &str = ".deleting";
/// The claim file inside a run directory in use.
const IN_USE: &str = ".in-use";

/// A run directory in use; see [`reserve`]. Dropping it releases the directory (and removes it
/// if nothing but the claim was ever written there).
#[derive(Debug)]
pub struct Claim {
    file: Option<File>,
    dir: PathBuf,
}

/// Serializes directory creation, marker transitions, and eviction across processes.
fn directory_lock(root: &Path) -> io::Result<File> {
    let lock = File::options().read(true).write(true).create(true).truncate(false).open(root.join(".cache-lifecycle.lock"))?;
    lock.lock()?;
    Ok(lock)
}

impl Claim {
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let Some(root) = self.dir.parent() else { return };
        let Ok(_guard) = directory_lock(root) else { return };
        drop(self.file.take());
        let _ = fs::remove_file(self.dir.join(IN_USE));
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Acquire a new directory. A job ticket is local to one engine, so another
/// process may already have used the preferred suffix.
pub fn reserve(root: &Path, instance: u64, revision: u32, preferred: u64) -> io::Result<Claim> {
    fs::create_dir_all(root)?;
    let _guard = directory_lock(root)?;
    let mut suffix = preferred;
    loop {
        let dir = root.join(run_dir_name(instance, revision, suffix));
        match fs::create_dir(&dir) {
            Ok(()) => {
                let claim = lock_marker(&dir);
                if claim.is_err() { let _ = fs::remove_dir(&dir); }
                return claim;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                suffix = suffix.checked_add(1).ok_or_else(|| io::Error::other("Run directory numbers exhausted"))?;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Mark a run directory in use until its claim is dropped.
pub fn claim(dir: &Path) -> io::Result<Claim> {
    let root = dir.parent().ok_or_else(|| io::Error::other("Run directory has no parent"))?;
    fs::create_dir_all(root)?;
    let _guard = directory_lock(root)?;
    fs::create_dir_all(dir)?;
    lock_marker(dir)
}

fn lock_marker(dir: &Path) -> io::Result<Claim> {
    let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(IN_USE))?;
    match file.try_lock() {
        Ok(()) => Ok(Claim { file: Some(file), dir: dir.to_path_buf() }),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(io::ErrorKind::ResourceBusy, format!("{} is in use by another Tenure", dir.display()))),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// True if a claim holds `dir`. Only tries the lock; never reads the file (on Windows the
/// lock is mandatory and a read would fail).
fn claimed(dir: &Path) -> bool {
    match File::options().read(true).write(true).open(dir.join(IN_USE)) {
        Ok(file) => file.try_lock().is_err(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        // Present but not openable: being deleted, or unreadable. Leave the directory alone.
        Err(_) => true,
    }
}

/// The highest job number among the run directories in `cache_dir` (0 if none), so a new
/// engine numbers its runs past directories an earlier session or another process left.
pub fn highest_job(cache_dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(cache_dir) else { return 0 };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let name = name.strip_suffix(DELETING).unwrap_or(&name).to_string();
            is_run_dir_name(&name).then(|| name.rsplit_once("-j")?.1.parse::<u64>().ok()).flatten()
        })
        .max()
        .unwrap_or(0)
}

/// Remove least recently used run directories until the rest fit in `cap_bytes`.
/// `protected` holds the directories of runs that are running or loaded. A directory that
/// cannot be removed (in use) is skipped, never an error.
pub fn prune(cache_dir: &Path, cap_bytes: u64, protected: &HashSet<PathBuf>) -> io::Result<Pruned> {
    let _guard = match directory_lock(cache_dir) {
        Ok(guard) => guard,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Pruned::default()),
        Err(e) => return Err(e),
    };
    let mut runs = Vec::new();
    for entry in fs::read_dir(cache_dir)?.flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|_| is_dir) else { continue };
        if name.strip_suffix(DELETING).is_some_and(is_run_dir_name) {
            // Left over from an earlier prune that could not finish.
            if let Err(e) = fs::remove_dir_all(&path) {
                log::debug!("Cached run {} still cannot be removed: {e}", path.display());
            }
            continue;
        }
        if !is_run_dir_name(name) {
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
        if protected.contains(&path) || claimed(&path) {
            continue;
        }
        let mut aside = path.clone().into_os_string();
        aside.push(DELETING);
        let aside = PathBuf::from(aside);
        if let Err(e) = fs::rename(&path, &aside) {
            // In use (Windows), or gone already. Try again next time.
            log::info!("Cached run {} is in use; keeping it for now ({e})", path.display());
            continue;
        }
        // Renamed aside, so it no longer counts as a run whether or not every file goes now.
        total = total.saturating_sub(bytes);
        match fs::remove_dir_all(&aside) {
            Ok(()) => {
                pruned.freed_bytes += bytes;
                pruned.removed.push(path);
            }
            Err(e) => log::warn!("Could not remove cached run {} yet: {e}", aside.display()),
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
            open_dir(&d).ok().and_then(|f| f.set_modified(when).ok());
        }
        dir
    }

    #[cfg(not(windows))]
    fn open_dir(dir: &Path) -> io::Result<fs::File> {
        fs::File::open(dir)
    }

    /// A directory handle that may set times: Windows needs backup semantics to open one.
    #[cfg(windows)]
    fn open_dir(dir: &Path) -> io::Result<fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir)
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

    /// A directory whose files cannot all be deleted is set aside, does not fail the prune,
    /// and goes on a later prune.
    #[cfg(unix)]
    #[test]
    fn a_run_that_cannot_be_deleted_yet_is_retried_later() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let stuck = run(root.path(), "i1-r1-j1", 64 * 1024, 100);
        let locked = stuck.join("index");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        let pruned = prune(root.path(), 0, &HashSet::new()).unwrap();
        assert!(pruned.removed.is_empty() && !stuck.exists());
        let aside = root.path().join("i1-r1-j1.deleting");
        assert!(aside.exists());
        fs::set_permissions(aside.join("index"), fs::Permissions::from_mode(0o700)).unwrap();
        prune(root.path(), 0, &HashSet::new()).unwrap();
        assert!(!aside.exists());
    }

    /// A claimed run (running or loaded, here or in another process) is skipped whole, even
    /// when nobody listed it as protected; released, it goes like any other.
    #[test]
    fn a_claimed_run_is_skipped_until_released() {
        let root = tempfile::tempdir().unwrap();
        let busy = run(root.path(), "i1-r1-j1", 64 * 1024, 100);
        let other = run(root.path(), "i2-r1-j7", 64 * 1024, 50);
        let claim = claim(&busy).unwrap();
        assert_eq!(super::claim(&busy).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        let pruned = prune(root.path(), 0, &HashSet::new()).unwrap();
        assert_eq!(pruned.removed, vec![other.clone()]);
        assert!(busy.join("index").join("data.bin").exists(), "a run in use must not be touched");
        assert_eq!(highest_job(root.path()), 1);
        drop(claim);
        assert!(!busy.join(IN_USE).exists() && busy.exists(), "release keeps what the run wrote");
        assert_eq!(prune(root.path(), 0, &HashSet::new()).unwrap().removed, vec![busy.clone()]);
        // A claim on a directory that gets nothing else is cleaned up with it.
        let empty = root.path().join("i3-r1-j9");
        drop(super::claim(&empty).unwrap());
        assert!(!empty.exists());
        assert_eq!(highest_job(root.path()), 0);
    }
}
