//! Physical memory, for the storage choice in DESIGN.md §5.
//!
//! Windows is the target; macOS and Linux are here so the engine behaves the same during
//! development. When the figure cannot be read, the engine assumes a 16 GiB machine, the low
//! end of what Tenure is built for.

const FALLBACK: u64 = 16 * 1024 * 1024 * 1024;

/// Installed physical memory in bytes.
pub fn physical_memory_bytes() -> u64 {
    detect().filter(|&bytes| bytes > 0).unwrap_or(FALLBACK)
}

#[cfg(windows)]
fn detect() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: MEMORYSTATUSEX is plain data; the call only writes into the struct we own, and
    // dwLength is set as the API requires.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut status) != 0).then_some(status.ullTotalPhys)
    }
}

#[cfg(target_os = "macos")]
fn detect() -> Option<u64> {
    extern "C" {
        fn sysctlbyname(name: *const std::ffi::c_char, oldp: *mut std::ffi::c_void, oldlenp: *mut usize, newp: *mut std::ffi::c_void, newlen: usize) -> i32;
    }
    let mut bytes: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: the name is NUL-terminated and the output buffer is a u64 with its length.
    let status = unsafe { sysctlbyname(c"hw.memsize".as_ptr(), (&mut bytes as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) };
    (status == 0 && len == std::mem::size_of::<u64>()).then_some(bytes)
}

#[cfg(target_os = "linux")]
fn detect() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib: u64 = text.lines().find_map(|line| line.strip_prefix("MemTotal:"))?.split_whitespace().next()?.parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn detect() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_machine_reports_a_plausible_amount() {
        let bytes = super::physical_memory_bytes();
        assert!(bytes >= 512 * 1024 * 1024 && bytes < 1 << 50, "{bytes}");
    }
}
