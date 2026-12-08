//! Private backing for memory maps of producer-owned files.

use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use memmap2::Mmap;

pub(crate) fn source(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Refuse intake while a writer is active. Release the handle after copying.
        options.share_mode(1); // FILE_SHARE_READ
    }
    options.open(path)
}

fn changed(before: &Metadata, after: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec()) {
            return true;
        }
    }
    before.len() != after.len() || before.modified().ok() != after.modified().ok()
}

#[cfg(target_os = "macos")]
fn clone_snapshot(source: &File, dir: Option<&Path>) -> io::Result<Option<File>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    let mut builder = tempfile::Builder::new();
    builder.permissions(std::fs::Permissions::from_mode(0o700));
    let private = match dir { Some(dir) => builder.tempdir_in(dir)?, None => builder.tempdir()? };
    let parent = File::open(private.path())?;
    // SAFETY: both descriptors and the NUL-terminated destination outlive
    // this call. APFS creates a distinct copy-on-write file in one operation.
    if unsafe { libc::fclonefileat(source.as_raw_fd(), parent.as_raw_fd(), c"capture".as_ptr(), 0) } != 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::EXDEV | libc::ENOTSUP | libc::EINVAL | libc::EPERM | libc::EACCES) => Ok(None),
            _ => Err(error),
        };
    }
    let copy = File::open(private.path().join("capture"))?;
    private.close()?;
    Ok(Some(copy))
}

/// Copy a single opened version to an anonymous temporary file. Only the private
/// copy is mapped. Unlink/replacement of the original pathname is harmless.
pub fn map(path: &Path, cache_dir: Option<&Path>) -> io::Result<(Option<Mmap>, Metadata)> {
    let mut input = source(path)?;
    let before = input.metadata()?;
    if !before.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Expected a regular capture file"));
    }
    if before.len() == 0 {
        return Ok((None, before));
    }
    let changed_error = || io::Error::other(format!("{} changed during intake. Wait for the transfer to finish and analyze again.", path.display()));
    #[cfg(target_os = "macos")]
    if let Some(private) = clone_snapshot(&input, cache_dir)? {
        if changed(&before, &input.metadata()?) { return Err(changed_error()); }
        // SAFETY: the clone has its own inode and has already been unlinked.
        return Ok((Some(unsafe { Mmap::map(&private)? }), before));
    }
    let mut output = match cache_dir {
        Some(dir) => tempfile::tempfile_in(dir)?,
        None => tempfile::tempfile()?,
    };
    let mut buffer = vec![0; 256 * 1024];
    let mut remaining = before.len();
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let count = input.read(&mut buffer[..limit])?;
        if count == 0 {
            break;
        }
        if buffer[..count].iter().all(|byte| *byte == 0) {
            output.seek(SeekFrom::Current(count as i64))?;
        } else {
            output.write_all(&buffer[..count])?;
        }
        remaining -= count as u64;
    }
    if remaining != 0 || changed(&before, &input.metadata()?) {
        return Err(changed_error());
    }
    output.set_len(before.len())?;
    // SAFETY: output is our private temporary file. The only writable handle
    // goes out of scope here and the producer has no access to the backing.
    let map = unsafe { Mmap::map(&output)? };
    #[cfg(unix)]
    {
        // Shared filesystems can have coarse timestamps. Compare the same open
        // descriptor with the private copy before allowing any parser to use it.
        input.rewind()?;
        for chunk in map.chunks(buffer.len()) {
            input.read_exact(&mut buffer[..chunk.len()]).map_err(|e| {
                if e.kind() == io::ErrorKind::UnexpectedEof { changed_error() } else { e }
            })?;
            if chunk != &buffer[..chunk.len()] { return Err(changed_error()); }
        }
        if changed(&before, &input.metadata()?) { return Err(changed_error()); }
    }
    Ok((Some(map), before))
}
