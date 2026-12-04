//! Free disk space, and telling a full disk from other I/O errors.
//!
//! A large heap needs room for its converted HPROF, for the index and, with the index on
//! disk, for the working files of the dominator pass. Running out halfway costs the user the
//! minutes already spent, so the engine looks first and says how much is missing.

use std::path::Path;
use std::sync::Mutex;

static OVERRIDE: Mutex<Option<u64>> = Mutex::new(None);

/// For tests: pretend every folder has this much free space. `None` asks the system again.
pub fn override_free_bytes(bytes: Option<u64>) {
    *OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

/// Bytes this user may still write on the volume that holds `path`. The path need not exist
/// yet: the nearest folder above it that does is asked. `None` when the system will not say,
/// in which case callers go ahead and let a write fail instead.
pub fn free_bytes(path: &Path) -> Option<u64> {
    if let Some(bytes) = *OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) {
        return Some(bytes);
    }
    let absolute = std::path::absolute(path).ok()?;
    let existing = absolute.ancestors().find(|p| p.is_dir())?;
    query(existing)
}

#[cfg(windows)]
fn query(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut available = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; the one output pointer is a
    // u64 we own, and the two optional outputs are null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(available)
}

#[cfg(unix)]
fn query(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` is NUL-terminated; `statvfs` only writes into the struct we own.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut stat) == 0).then(|| (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
}

#[cfg(not(any(windows, unix)))]
fn query(_: &Path) -> Option<u64> {
    None
}

/// Whether an I/O error says the disk (or the user's quota on it) is full.
pub fn is_full(error: &std::io::Error) -> bool {
    let code = error.raw_os_error();
    // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL, ERROR_DISK_QUOTA_EXCEEDED; ENOSPC, EDQUOT.
    error.kind() == std::io::ErrorKind::StorageFull
        || error.kind() == std::io::ErrorKind::QuotaExceeded
        || (cfg!(windows) && matches!(code, Some(39 | 112 | 1295)))
        || (cfg!(unix) && code == Some(28))
}

/// "640 MB", "1.8 GB", "23 GB": sizes as a person would say them.
pub fn size(bytes: u64) -> String {
    const MB: f64 = 1e6;
    const GB: f64 = 1e9;
    let b = bytes as f64;
    if b < 10.0 * MB {
        format!("{:.1} MB", (b / MB).max(0.1))
    } else if b < 995.0 * MB {
        format!("{:.0} MB", b / MB)
    } else if b < 9.95 * GB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.0} GB", b / GB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_is_reported_for_folders_that_do_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        let free = free_bytes(&dir.path().join("not/made/yet")).expect("free space");
        assert!(free > 0 && free < 1 << 60, "{free}");
        assert_eq!(free_bytes(dir.path()).map(|b| b > 0), Some(true));
    }

    #[test]
    fn sizes_read_naturally_and_full_disks_are_recognised() {
        assert_eq!(size(0), "0.1 MB");
        assert_eq!(size(640_000_000), "640 MB");
        assert_eq!(size(1_800_000_000), "1.8 GB");
        assert_eq!(size(23_400_000_000), "23 GB");
        assert!(is_full(&std::io::Error::from(std::io::ErrorKind::StorageFull)));
        assert!(is_full(&std::io::Error::from_raw_os_error(if cfg!(windows) { 112 } else { 28 })));
        assert!(!is_full(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)));
    }
}
