//! A read-only view of one capture file.
//!
//! Files are memory-mapped. A member of an uncompressed archive is a sub-range of its parent's
//! mapping, so opening a 4 GB core inside a tar costs nothing. Inflated members live in memory
//! or in a session temp file, behind the same type.

use std::path::Path;
use std::sync::Arc;

use memmap2::Mmap;

use crate::error::{CaptureError, Result};

enum Backing {
    Map(Mmap),
    Mem(Vec<u8>),
}

impl Backing {
    fn bytes(&self) -> &[u8] {
        match self {
            Backing::Map(m) => m,
            Backing::Mem(v) => v,
        }
    }
}

/// Cheap to clone; clones share the mapping.
#[derive(Clone)]
pub struct Input {
    name: Arc<str>,
    backing: Arc<Backing>,
    start: usize,
    len: usize,
    /// Last-modified time of the outermost file, milliseconds since the Unix epoch.
    modified: i64,
}

impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Input").field("name", &self.name).field("len", &self.len).finish()
    }
}

impl Input {
    /// Map a file. The name is the file name without its directory.
    pub fn open(path: &Path) -> Result<Input> {
        Self::open_cancellable(path, &|| false)
    }

    pub(crate) fn open_cancellable(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Input> {
        let (map, meta) = crate::snapshot::map_cancellable(path, None, cancelled).map_err(|error| {
            if error.kind() == std::io::ErrorKind::Interrupted && cancelled() {
                CaptureError::Cancelled
            } else {
                CaptureError::Io(error)
            }
        })?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let name: Arc<str> = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into();
        let Some(map) = map else {
            return Ok(Input { name, backing: Arc::new(Backing::Mem(Vec::new())), start: 0, len: 0, modified });
        };
        let len = map.len();
        Ok(Input { name, backing: Arc::new(Backing::Map(map)), start: 0, len, modified })
    }

    pub fn from_vec(name: impl Into<Arc<str>>, bytes: Vec<u8>, modified: i64) -> Input {
        let len = bytes.len();
        Input { name: name.into(), backing: Arc::new(Backing::Mem(bytes)), start: 0, len, modified }
    }

    /// A member of this input (a tar entry, a stored ZIP entry), sharing the mapping.
    pub fn slice(&self, name: impl Into<Arc<str>>, start: u64, len: u64) -> Result<Input> {
        let end = start.checked_add(len).filter(|&e| e <= self.len as u64);
        if end.is_none() {
            return Err(CaptureError::Truncated { offset: start });
        }
        Ok(Input {
            name: name.into(),
            backing: self.backing.clone(),
            start: self.start + start as usize,
            len: len as usize,
            modified: self.modified,
        })
    }

    pub fn renamed(&self, name: impl Into<Arc<str>>) -> Input {
        Input { name: name.into(), ..self.clone() }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn modified(&self) -> i64 {
        self.modified
    }

    pub fn len(&self) -> u64 {
        self.len as u64
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The whole input.
    pub fn bytes(&self) -> &[u8] {
        &self.backing.bytes()[self.start..self.start + self.len]
    }

    /// `n` bytes at `at`, or the workbench's truncation error.
    pub fn at(&self, at: u64, n: u64) -> Result<&[u8]> {
        match at.checked_add(n) {
            Some(end) if end <= self.len as u64 => Ok(&self.bytes()[at as usize..end as usize]),
            _ => Err(CaptureError::Truncated { offset: at }),
        }
    }

    /// Up to `n` bytes at `at`; shorter at end of file, empty past it.
    pub fn peek(&self, at: u64, n: u64) -> &[u8] {
        let all = self.bytes();
        let from = (at.min(self.len as u64)) as usize;
        let to = (at.saturating_add(n).min(self.len as u64)) as usize;
        &all[from..to]
    }

    /// Up to the last `n` bytes.
    pub fn tail(&self, n: u64) -> &[u8] {
        let all = self.bytes();
        &all[all.len().saturating_sub(n as usize)..]
    }

    /// Unsigned integer of `width` 1, 2, 4 or 8 bytes.
    pub fn uint(&self, at: u64, width: u8, little_endian: bool) -> Result<u64> {
        let b = self.at(at, width as u64)?;
        Ok(read_uint(b, little_endian))
    }

    pub fn u8(&self, at: u64) -> Result<u8> {
        Ok(self.at(at, 1)?[0])
    }
    pub fn u16(&self, at: u64, le: bool) -> Result<u16> {
        Ok(self.uint(at, 2, le)? as u16)
    }
    pub fn u32(&self, at: u64, le: bool) -> Result<u32> {
        Ok(self.uint(at, 4, le)? as u32)
    }
    pub fn u64(&self, at: u64, le: bool) -> Result<u64> {
        self.uint(at, 8, le)
    }
}

/// Decode an unsigned integer from exactly 1, 2, 4 or 8 bytes.
pub fn read_uint(b: &[u8], little_endian: bool) -> u64 {
    let mut v = 0u64;
    if little_endian {
        for &x in b.iter().rev() {
            v = (v << 8) | x as u64;
        }
    } else {
        for &x in b {
            v = (v << 8) | x as u64;
        }
    }
    v
}

/// Sign-extend a `width`-byte value read with [`read_uint`].
pub fn sign_extend(v: u64, width: u8) -> i64 {
    let shift = 64 - 8 * width as u32;
    ((v << shift) as i64) >> shift
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_slice_keeps_the_snapshot_after_source_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("member.tar");
        std::fs::write(&source, b"header member").unwrap();
        let archive = Input::open(&source).unwrap();
        let member = archive.slice("member", 7, 6).unwrap();
        std::fs::write(source, b"next").unwrap();
        assert_eq!(member.bytes(), b"member");
    }

    #[test]
    fn integers_and_bounds() {
        let input = Input::from_vec("t", vec![0x12, 0x34, 0x56, 0x78, 0xff, 0xfe], 0);
        assert_eq!(input.u16(0, false).unwrap(), 0x1234);
        assert_eq!(input.u16(0, true).unwrap(), 0x3412);
        assert_eq!(input.u32(0, false).unwrap(), 0x1234_5678);
        assert_eq!(sign_extend(input.uint(4, 2, false).unwrap(), 2), -2);
        assert!(matches!(input.u32(4, false), Err(CaptureError::Truncated { offset: 4 })));
        assert_eq!(input.peek(4, 100), &[0xff, 0xfe]);
        assert_eq!(input.tail(2), &[0xff, 0xfe]);
        let member = input.slice("m", 2, 3).unwrap();
        assert_eq!(member.bytes(), &[0x56, 0x78, 0xff]);
        assert!(input.slice("m", 4, 3).is_err());
    }
}
