//! Sparse output files. A generated HPROF is mostly zero-filled primitive arrays when no core
//! supplied their contents; written as holes, they take no room on disk.

use std::fs::File;
use std::io;

/// Ask the file system to store unwritten ranges of `file` as holes. Call before writing.
///
/// APFS and most Unix file systems do this for any file that is seeked past its end. NTFS
/// needs to be asked (`FSCTL_SET_SPARSE`); without it the result is the same bytes, stored in
/// full. A file system that has no sparse files (FAT32 and exFAT on a USB stick) is not an
/// error: the output is still correct, just larger.
pub fn mark_sparse(file: &File) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
        use windows_sys::Win32::System::IO::DeviceIoControl;

        let mut returned = 0u32;
        // SAFETY: the handle is open and owned by `file` for the duration of the call; no
        // input or output buffers are passed, and the call is synchronous (no OVERLAPPED).
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_SPARSE,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error().map(|c| c as u32) {
                Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => Ok(()),
                _ => Err(err),
            };
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        Ok(())
    }
}
