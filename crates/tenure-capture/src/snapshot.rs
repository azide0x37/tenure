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

/// Copy a single opened version to an anonymous temporary file. Only the private
/// copy is mapped. Unlink/replacement of the original pathname is harmless.
pub fn map(path: &Path, cache_dir: Option<&Path>) -> io::Result<(Option<Mmap>, Metadata)> {
    let mut input = source(path)?;
    let before = input.metadata()?;
    if !before.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Expected a regular capture file"));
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
        return Err(io::Error::other(format!("{} changed during intake. Wait for the transfer to finish and analyze again.", path.display())));
    }
    if before.len() == 0 {
        return Ok((None, before));
    }
    output.set_len(before.len())?;
    // SAFETY: output is our private temporary file. The only writable handle
    // goes out of scope here and the producer has no access to the backing.
    let map = unsafe { Mmap::map(&output)? };
    Ok((Some(map), before))
}
