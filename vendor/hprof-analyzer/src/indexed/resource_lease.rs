//! Cooperative cross-process admission, held for the lifetime of analysis data.
//! OS file locks release after crashes. Records contain only reserved byte counts.
use super::{resource_plan::Plan, resource_probe::Limits};
use anyhow::{ensure, Context, Result};
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, thiserror::Error)]
// Tenure: the message no longer names HeapLens or "dump editors" or suggests a mode the host
// chooses itself; Tenure words its own message from the two fields.
#[error("Analysis needs an estimated {required_mib} MiB of memory, but only {available_mib} MiB is available for it now.")]
pub struct ResourceError {
    pub required_mib: u64,
    pub available_mib: u64,
}

/// One admitted reservation, held for the lifetime of the analysis data.
///
/// Tenure: the reserved byte count is carried in the file name
/// (`lease-<16 hex digits>-<random>`) as well as in its 8-byte content. Other processes read
/// it from the name: on Windows `File::lock` is a mandatory `LockFileEx` over the whole file,
/// so reading the content through a second handle fails with ERROR_LOCK_VIOLATION (33) for
/// as long as the owner lives. That made every analysis after the first fail while an earlier
/// result was still loaded. Dropping a lease closes (and so unlocks) the file before deleting
/// it, so no other process ever meets a locked file that is pending deletion.
#[derive(Debug)]
pub(crate) struct Lease {
    file: Option<std::fs::File>,
    path: PathBuf,
}
impl Drop for Lease {
    fn drop(&mut self) {
        // Closing releases the lock; a scanner that sees the file unlocked in between treats
        // it as stale and may delete it first, which is fine.
        drop(self.file.take());
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::debug!("Released resource reservation {} not removed: {error}", self.path.display());
            }
        }
    }
}
const MIB: u64 = 1024 * 1024;
const PREFIX: &str = "lease-";
// Tenure: the host may keep admission records inside its own cache (portable mode) instead of
// the per-user HeapLens directory.
static DIRECTORY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
/// Keep admission records under `path` (absolute) from now on.
pub fn set_directory(path: PathBuf) {
    *DIRECTORY.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
}
// Tenure addition: fixed (total, available) memory figures instead of the OS's, for the
// host's own tests of what happens when admission runs out. Process-wide.
static LIMITS: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);
#[doc(hidden)]
pub fn override_memory_limits(limits: Option<(u64, u64)>) {
    *LIMITS.lock().unwrap_or_else(|e| e.into_inner()) = limits;
}
fn limits() -> Result<Limits> {
    match *LIMITS.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((total, available)) => Limits { total, available }.validate(),
        None => super::resource_probe::read(),
    }
}
/// Tenure addition: bytes a new analysis could reserve right now (what `Lease::acquire`
/// would compare its plan against), without reserving anything. Lets the host release
/// results it keeps loaded before starting work that would be refused.
pub fn admission_headroom() -> Result<u64> {
    let room = admission_room()?;
    Ok(room.budget.min(room.free_now))
}
/// Tenure addition: the two figures a plan is admitted against (see `Plan::free_now`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// What is left of the machine's budget (three quarters of its memory) after every
    /// reservation held by this and other processes.
    pub budget: u64,
    /// Nine tenths of the memory the system reports available at this moment.
    pub free_now: u64,
}
impl Room {
    /// Whether a plan of `bytes`, of which `free_now` must be free at this moment, fits.
    pub fn admits(&self, bytes: u64, free_now: u64) -> bool {
        bytes <= self.budget && free_now <= self.free_now
    }
}
pub fn admission_room() -> Result<Room> {
    let root = root()?;
    let (room, _gate) = budget(&root, limits()?)?;
    Ok(room)
}
/// Tenure addition: the most one analysis could ever reserve on this machine, with nothing
/// else loaded and all of its memory free. A plan above this can never be admitted here.
pub fn admission_ceiling() -> Result<u64> {
    let limits = limits()?;
    Ok(limits.total - limits.total / 4)
}
/// Tenure: the reservation a lease file name declares, `None` for names without one (older
/// HeapLens records, or anything else starting with `lease-`).
fn declared_bytes(name: &str) -> Option<u64> {
    let rest = name.strip_prefix(PREFIX)?;
    let (hex, tail) = (rest.get(..16)?, rest.get(16..)?);
    if !tail.starts_with('-') || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}
fn root() -> Result<PathBuf> {
    let chosen = DIRECTORY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(root) = chosen {
        return Ok(root);
    }
    Ok(match super::storage::StorageOptions::default().directory() {
        Ok(default) => default
            .parent()
            .context("Missing resource directory")?
            .join("resources-v1"),
        Err(_) => fallback_root()?,
    })
}
/// Take the coordinator lock and work out what is left of the budget. The returned file
/// holds the lock; drop it to let other processes in.
fn budget(root: &Path, limits: Limits) -> Result<(Room, std::fs::File)> {
    limits.validate()?;
    ensure!(root.is_absolute(), "Resource directory must be absolute");
    private(root)?;
    let coordinator = root.join("coordinator");
    if coordinator.exists() {
        check_file(&coordinator)?;
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let gate = options.open(coordinator)?;
    let start = std::time::Instant::now();
    loop {
        match gate.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed().as_secs() < 5 => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(error) => anyhow::bail!("Resource coordinator lock failed: {error}"),
        }
    }
    let mut reserved = 0u64;
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(PREFIX) {
            continue;
        }
        let declared = declared_bytes(&name);
        if let Err(error) = check_file(&entry.path()) {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            return Err(error);
        }
        let mut file = match OpenOptions::new().read(true).write(true).open(entry.path()) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            // Tenure: Windows refuses to open a file that is being deleted (a lease released
            // a moment ago by another process). Count what its name declares: failing closed
            // costs at most one refusal, which the host retries.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && declared.is_some() => {
                reserved = reserved
                    .checked_add(declared.unwrap_or(0))
                    .context("Resource reservation overflow")?;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        match file.try_lock() {
            Ok(()) => {
                // Stale lease from a terminated process, not a user artifact.
                drop(file);
                // Tenure: an unlocked lease is nobody's; if it cannot be removed (Windows:
                // another scanner has it open, or it is already being deleted) it still
                // reserves nothing, so do not fail admission over it.
                if let Err(error) = std::fs::remove_file(entry.path()) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        log::debug!("Stale resource reservation {name} not removed yet: {error}");
                    }
                }
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let bytes = match declared {
                    // Tenure: never read a file another process holds locked (see `Lease`).
                    Some(bytes) => bytes,
                    None => {
                        // A record written before the count moved into the name. Readable
                        // where locks are advisory (Unix); on Windows this fails closed.
                        ensure!(
                            file.metadata()?.len() == 8,
                            "Invalid active resource reservation"
                        );
                        let mut bytes = [0; 8];
                        file.read_exact(&mut bytes)
                            .context("Invalid active resource reservation")?;
                        u64::from_le_bytes(bytes)
                    }
                };
                reserved = reserved
                    .checked_add(bytes)
                    .context("Resource reservation overflow")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    // Leave 25% of physical/container capacity to the host and OS. Current
    // availability is a second gate; active reservations are not credited
    // back just because some of their pages have not been touched yet.
    let ceiling = limits.total - limits.total / 4;
    let headroom = limits.available - limits.available / 10;
    Ok((Room { budget: ceiling.saturating_sub(reserved), free_now: headroom }, gate))
}
impl Lease {
    pub fn acquire(plan: Plan) -> Result<Arc<Self>> {
        Self::in_directory(plan, &root()?, limits()?)
    }
    fn in_directory(plan: Plan, root: &Path, limits: Limits) -> Result<Arc<Self>> {
        let (room, gate) = budget(root, limits)?;
        if !room.admits(plan.bytes, plan.free_now) {
            // Report the gate that refused: the budget, or what is free at this moment.
            let (required, available) = if plan.bytes > room.budget { (plan.bytes, room.budget) } else { (plan.free_now, room.free_now) };
            return Err(ResourceError {
                required_mib: required.div_ceil(MIB),
                available_mib: available / MIB,
            }
            .into());
        }
        let available = room.budget.min(room.free_now);
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{PREFIX}{:016x}-", plan.bytes))
            .tempfile_in(root)?
            .keep()
            .map_err(|e| e.error)?;
        let mut lease = Self { file: Some(file), path };
        let file = lease.file.as_mut().expect("lease file");
        file.lock()?;
        file.write_all(&plan.bytes.to_le_bytes())?;
        file.flush()?;
        log::info!("Resource admission: estimated {} MiB; {} MiB budget headroom (cooperative estimate, not an RSS limit)",
            plan.bytes.div_ceil(MIB), available / MIB);
        // Gate drops only after the new locked, complete lease is visible.
        drop(gate);
        Ok(Arc::new(lease))
    }
}
#[cfg(unix)]
fn fallback_root() -> Result<PathBuf> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // Headless services need not have HOME. Keep shared /tmp namespaces
    // distinct per effective user; the directory is still checked as private.
    Ok(std::env::temp_dir().join(format!("HeapLens-resources-v1-{}", unsafe { geteuid() })))
}
#[cfg(windows)]
fn fallback_root() -> Result<PathBuf> {
    // Do not fall back to a potentially shared Windows system temp directory.
    Ok(PathBuf::from(
        std::env::var_os("USERPROFILE")
            .context("A private user profile is required for resource admission")?,
    )
    .join("AppData/Local/HeapLens/resources-v1"))
}
#[cfg(not(any(unix, windows)))]
fn fallback_root() -> Result<PathBuf> {
    anyhow::bail!("A private resource directory is required")
}
fn private(path: &Path) -> Result<()> {
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(path)?;
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "Resource directory must be real and private"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "Resource directory must have permissions 0700"
        );
    }
    Ok(())
}
fn check_file(path: &PathBuf) -> Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "Invalid resource reservation file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "Resource reservation must be private"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A plan that, like memory storage, must find its whole reservation free.
    fn plan(bytes: u64) -> Plan {
        Plan { bytes, free_now: bytes }
    }
    #[test]
    fn a_plan_may_need_less_free_now_than_it_reserves() {
        let root = root();
        // 1000 total: budget 750. 300 available: 270 free now.
        let limits = Limits { total: 1000, available: 300 };
        assert!(Lease::in_directory(plan(400), root.path(), limits).is_err());
        let held = Lease::in_directory(Plan { bytes: 400, free_now: 200 }, root.path(), limits).unwrap();
        // The whole reservation counts against the budget, not only what had to be free.
        let error = Lease::in_directory(Plan { bytes: 351, free_now: 0 }, root.path(), limits).unwrap_err();
        let error = error.downcast_ref::<ResourceError>().unwrap();
        assert_eq!((error.required_mib, error.available_mib), (1, 0));
        Lease::in_directory(Plan { bytes: 350, free_now: 0 }, root.path(), limits).unwrap();
        drop(held);
    }
    fn root() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        root
    }
    #[test]
    fn leases_account_for_retained_states_reject_overcommit_and_release_on_drop() {
        let root = root();
        let limits = Limits {
            total: 1000,
            available: 1000,
        };
        let one = Lease::in_directory(plan(400), root.path(), limits).unwrap();
        let retained = one.clone();
        drop(one);
        assert!(Lease::in_directory(plan(400), root.path(), limits).is_err());
        drop(retained);
        Lease::in_directory(plan(700), root.path(), limits).unwrap();
        assert!(Lease::in_directory(plan(901), root.path(), limits).is_err());
    }
    #[test]
    fn stale_leases_are_recovered_but_invalid_active_records_fail_closed() {
        let root = root();
        let mut stale = tempfile::Builder::new()
            .prefix("lease-")
            .tempfile_in(root.path())
            .unwrap();
        stale.write_all(b"abandoned").unwrap();
        let (_, path) = stale.keep().unwrap();
        Lease::in_directory(
            plan(1),
            root.path(),
            Limits {
                total: 1000,
                available: 1000,
            },
        )
        .unwrap();
        assert!(!path.exists());
        let active = tempfile::Builder::new()
            .prefix("lease-")
            .tempfile_in(root.path())
            .unwrap();
        active.as_file().lock().unwrap();
        assert!(Lease::in_directory(
            plan(1),
            root.path(),
            Limits {
                total: 1000,
                available: 1000
            }
        )
        .is_err());
    }
    // Tenure: the reservation travels in the lease's name, and a held lease is never read.
    #[test]
    fn lease_names_declare_their_reservation() {
        assert_eq!(declared_bytes("lease-0000000000000190-AbC123"), Some(400));
        assert_eq!(declared_bytes("lease-ffffffffffffffff-x"), Some(u64::MAX));
        for name in ["lease-", "lease-abc", "lease-0000000000000190", "lease-000000000000019g-x",
            "lease-0000000000000190x", "coordinator", "lease-Xf3k9a"] {
            assert_eq!(declared_bytes(name), None, "{name}");
        }
        let root = root();
        let limits = Limits { total: 1000, available: 1000 };
        let lease = Lease::in_directory(plan(400), root.path(), limits).unwrap();
        let name = lease.path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(declared_bytes(&name), Some(400));
        // The owner keeps the count in the content too (read through its own handle: on
        // Windows no other handle may read a locked file).
        assert_eq!(lease.file.as_ref().unwrap().metadata().unwrap().len(), 8);
        let path = lease.path.clone();
        drop(lease);
        assert!(!path.exists(), "a released lease is deleted");
    }
    // Tenure: the failure first seen on Windows. A second analysis must be admitted while an
    // earlier one still holds its lease (there, reading a held lease fails with error 33).
    #[test]
    fn a_second_reservation_is_admitted_while_the_first_is_held() {
        let root = root();
        let limits = Limits { total: 1000, available: 1000 };
        let first = Lease::in_directory(plan(300), root.path(), limits).unwrap();
        let second = Lease::in_directory(plan(300), root.path(), limits).unwrap();
        // 750 is the ceiling: 600 held, so 151 no longer fits but 150 does.
        assert!(Lease::in_directory(plan(151), root.path(), limits).is_err());
        let third = Lease::in_directory(plan(150), root.path(), limits).unwrap();
        drop((first, third));
        Lease::in_directory(plan(450), root.path(), limits).unwrap();
        drop(second);
    }
    // Tenure: a held lease whose content cannot be read (as on Windows) is accounted from its
    // name alone; the content is not consulted.
    #[test]
    fn a_locked_lease_is_counted_from_its_name_without_reading_it() {
        let root = root();
        let held = tempfile::Builder::new()
            .prefix("lease-00000000000001f4-")
            .tempfile_in(root.path())
            .unwrap();
        held.as_file().write_all(b"not a count").unwrap();
        held.as_file().lock().unwrap();
        let limits = Limits { total: 1000, available: 1000 };
        assert_eq!(budget(root.path(), limits).unwrap().0.budget, 250);
        let error = Lease::in_directory(plan(251), root.path(), limits).unwrap_err();
        let refusal = error.downcast_ref::<ResourceError>().unwrap();
        assert!(!refusal.to_string().contains("HeapLens"));
        Lease::in_directory(plan(250), root.path(), limits).unwrap();
        // An unlocked one is stale whatever its name says, and is removed.
        held.as_file().unlock().unwrap();
        assert_eq!(budget(root.path(), limits).unwrap().0.budget, 750);
    }
    #[test]
    fn child_reservation_holder() {
        let Some(root) = std::env::var_os("HEAPLENS_RESOURCE_TEST_ROOT") else {
            return;
        };
        let _lease = Lease::in_directory(
            plan(400),
            Path::new(&root),
            Limits {
                total: 1000,
                available: 1000,
            },
        )
        .unwrap();
        println!("LEASE_READY");
        std::io::stdout().flush().unwrap();
        let mut byte = [0];
        let _ = std::io::stdin().read_exact(&mut byte);
    }
    #[test]
    fn separate_processes_share_admission_and_a_killed_process_releases_its_lock() {
        use std::{
            io::BufRead,
            process::{Command, Stdio},
        };
        let root = root();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "indexed::resource_lease::tests::child_reservation_holder",
                "--nocapture",
            ])
            .env("HEAPLENS_RESOURCE_TEST_ROOT", root.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        let ready = output
            .lines()
            .map_while(std::result::Result::ok)
            .any(|s| s.contains("LEASE_READY"));
        let rejected = Lease::in_directory(
            plan(400),
            root.path(),
            Limits {
                total: 1000,
                available: 1000,
            },
        )
        .is_err();
        let _ = child.kill();
        child.wait().unwrap();
        assert!(ready && rejected);
        Lease::in_directory(
            plan(700),
            root.path(),
            Limits {
                total: 1000,
                available: 1000,
            },
        )
        .unwrap();
    }
}
