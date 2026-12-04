//! Owned vectors and validated immutable mapped columns share slice access.
use anyhow::{ensure, Result};
use memmap2::{Mmap, MmapMut};
use std::{
    fs::File,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::Arc,
};

// Only integer types with no invalid bit patterns are implemented here.
pub(crate) trait Element: Copy + std::fmt::Debug + PartialEq {}
impl Element for u8 {}
impl Element for u32 {}
impl Element for u64 {}

#[derive(Debug, Clone)]
pub(crate) enum Column<T: Element> {
    Memory(Vec<T>),
    Mapped {
        map: Arc<Mmap>,
        len: usize,
        marker: PhantomData<T>,
    },
}
impl<T: Element> Column<T> {
    pub fn map(path: &Path) -> Result<Self> {
        ensure!(
            cfg!(target_endian = "little"),
            "Disk columns require little-endian storage"
        );
        let file = File::open(path)?;
        let size = usize::try_from(file.metadata()?.len())?;
        ensure!(
            size % std::mem::size_of::<T>() == 0,
            "Invalid column length"
        );
        if size == 0 {
            return Ok(Self::Memory(Vec::new()));
        }
        // The caller owns this private immutable index. No mutable mappings exist.
        let map = unsafe { Mmap::map(&file)? };
        ensure!(
            (map.as_ptr() as usize) % std::mem::align_of::<T>() == 0,
            "Unaligned column"
        );
        Ok(Self::Mapped {
            map: Arc::new(map),
            len: size / std::mem::size_of::<T>(),
            marker: PhantomData,
        })
    }
}
impl<T: Element> From<Vec<T>> for Column<T> {
    fn from(value: Vec<T>) -> Self {
        Self::Memory(value)
    }
}
impl<T: Element> Deref for Column<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Self::Memory(values) => values,
            Self::Mapped { map, len, .. } => {
                // Alignment/length validated at construction; T has all bit patterns.
                unsafe { std::slice::from_raw_parts(map.as_ptr().cast::<T>(), *len) }
            }
        }
    }
}

// Tenure: comparisons by content, so callers and tests can treat a column as its slice.
impl<T: Element> PartialEq for Column<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl<T: Element> PartialEq<Vec<T>> for Column<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        **self == other[..]
    }
}

// ---------------------------------------------------------------------------------------------
// Tenure addition: working arrays that can live in a file.
//
// The dominator pass needs a handful of arrays with one entry per object. Held in anonymous
// memory they are a hard requirement: on Windows they count against the commit limit, and a
// failed allocation ends the process. Held in a file that is mapped shared, the same arrays are
// ordinary page cache: the system writes pages out and drops them when memory is short and
// reads them back when they are touched. Memory then decides how fast the pass runs, not
// whether it can run.

/// Where working arrays go: `None` keeps them in memory.
pub(crate) type Spill<'a> = Option<&'a Path>;

/// A mutable array with one entry per object, in memory or in a file of its own. The file is
/// removed when the array is dropped, or kept mapped read-only by [`Work::freeze`].
pub(crate) enum Work<T: Element> {
    Memory(Vec<T>),
    File(FileArray<T>),
}

pub(crate) struct FileArray<T: Element> {
    /// `None` only while dropping.
    map: Option<MmapMut>,
    path: PathBuf,
    len: usize,
    marker: PhantomData<T>,
}

/// Have the file system set aside `bytes` for a new, empty file, so that a full disk is
/// reported now. Windows needs nothing: extending a file that is not sparse allocates its
/// clusters. A file system that cannot reserve is left to do what it does.
#[cfg(target_os = "macos")]
fn reserve_blocks(file: &std::fs::File, bytes: u64) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let mut store = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: bytes as libc::off_t,
        fst_bytesalloc: 0,
    };
    // SAFETY: the descriptor is open for the duration of the call and `store` is ours.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut store) } == -1 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOSPC) || error.raw_os_error() == Some(libc::EDQUOT) {
            return Err(error);
        }
        log::debug!("Working file not preallocated: {error}");
    }
    Ok(())
}
#[cfg(all(unix, not(target_os = "macos")))]
fn reserve_blocks(file: &std::fs::File, bytes: u64) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor is open for the duration of the call.
    let code = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, bytes as libc::off_t) };
    if code == libc::ENOSPC || code == libc::EDQUOT {
        return Err(std::io::Error::from_raw_os_error(code));
    }
    if code != 0 {
        log::debug!("Working file not preallocated: {}", std::io::Error::from_raw_os_error(code));
    }
    Ok(())
}
#[cfg(not(unix))]
fn reserve_blocks(_: &std::fs::File, _: u64) -> std::io::Result<()> {
    Ok(())
}

impl<T: Element> Work<T> {
    /// `len` entries of `value`. With a spill directory the entries are in `<name>.work` there.
    pub fn filled(len: usize, value: T, spill: Spill<'_>, name: &str) -> Result<Self> {
        let Some(dir) = spill.filter(|_| len > 0) else {
            return Ok(Self::Memory(vec![value; len]));
        };
        ensure!(
            cfg!(target_endian = "little"),
            "Disk columns require little-endian storage"
        );
        let bytes = (len as u64)
            .checked_mul(std::mem::size_of::<T>() as u64)
            .ok_or_else(|| anyhow::anyhow!("Working array too large"))?;
        let path = dir.join(format!("{name}.work"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        // A new file reads as zeros, so an all-zero array costs no write here. The blocks are
        // claimed first: writing through a mapping to a file whose blocks the disk cannot
        // supply kills the process (a bus error), where a refusal here is an ordinary error.
        if let Err(error) = reserve_blocks(&file, bytes).and_then(|()| file.set_len(bytes)) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(error.into());
        }
        // The file is private to this computation: nothing else opens or resizes it.
        let map = match unsafe { MmapMut::map_mut(&file) } {
            Ok(map) => map,
            Err(error) => {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(error.into());
            }
        };
        let mut array = FileArray {
            map: Some(map),
            path,
            len,
            marker: PhantomData,
        };
        ensure!(
            (array.map.as_ref().unwrap().as_ptr() as usize) % std::mem::align_of::<T>() == 0,
            "Unaligned column"
        );
        // Zero is what the new file already holds; anything else is written once, in order.
        let zero = unsafe { std::mem::zeroed::<T>() };
        if value != zero {
            array.slice_mut().fill(value);
        }
        Ok(Self::File(array))
    }

    /// The finished array, read-only. A file-backed one stays mapped and its file stays on
    /// disk until the directory it is in is removed.
    pub fn freeze(self) -> Result<Column<T>> {
        match self {
            Self::Memory(values) => Ok(Column::Memory(values)),
            Self::File(mut array) => {
                let map = array.map.take().expect("mapped until dropped");
                let len = array.len;
                // Keep the file: forget the path so `Drop` leaves it in place.
                array.path = PathBuf::new();
                Ok(Column::Mapped {
                    map: Arc::new(map.make_read_only()?),
                    len,
                    marker: PhantomData,
                })
            }
        }
    }
}

impl<T: Element> FileArray<T> {
    fn slice(&self) -> &[T] {
        let map = self.map.as_ref().expect("mapped until dropped");
        // Alignment and length were checked at construction; T has all bit patterns.
        unsafe { std::slice::from_raw_parts(map.as_ptr().cast::<T>(), self.len) }
    }
    fn slice_mut(&mut self) -> &mut [T] {
        let len = self.len;
        let map = self.map.as_mut().expect("mapped until dropped");
        unsafe { std::slice::from_raw_parts_mut(map.as_mut_ptr().cast::<T>(), len) }
    }
}

impl<T: Element> Drop for FileArray<T> {
    fn drop(&mut self) {
        // Unmap first: Windows will not delete a file that is still mapped.
        self.map = None;
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl<T: Element> Deref for Work<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Self::Memory(values) => values,
            Self::File(array) => array.slice(),
        }
    }
}
impl<T: Element> DerefMut for Work<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        match self {
            Self::Memory(values) => values,
            Self::File(array) => array.slice_mut(),
        }
    }
}

/// A directory for working arrays, removed with everything in it when dropped. Hold it after
/// the arrays (fields drop in declaration order) so that their mappings are gone first.
#[derive(Debug)]
pub(crate) struct SpillDir(PathBuf);

impl SpillDir {
    pub fn create(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;
        Ok(Self(path.to_path_buf()))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for SpillDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod work_tests {
    use super::*;

    #[test]
    fn file_backed_arrays_behave_like_vectors_and_clean_up_after_themselves() {
        let root = tempfile::tempdir().unwrap();
        let spill = SpillDir::create(&root.path().join("work")).unwrap();
        for dir in [None, Some(spill.path())] {
            let mut zeros = Work::<u64>::filled(1000, 0, dir, "zeros").unwrap();
            let mut ones = Work::<u32>::filled(1000, u32::MAX, dir, "ones").unwrap();
            assert!(zeros.iter().all(|&v| v == 0) && ones.iter().all(|&v| v == u32::MAX));
            zeros[7] = 70;
            ones[999] = 9;
            assert_eq!((zeros[7], ones[999], ones[0], zeros.len()), (70, 9, u32::MAX, 1000));
            assert!(Work::<u32>::filled(0, 5, dir, "empty").unwrap().is_empty());
            // Dropped arrays take their files with them; frozen ones stay readable.
            drop(ones);
            let frozen = zeros.freeze().unwrap();
            assert_eq!((frozen[7], frozen[8], frozen.len()), (70, 0, 1000));
            if let Some(dir) = dir {
                assert!(!dir.join("ones.work").exists() && !dir.join("empty.work").exists());
                assert_eq!(std::fs::metadata(dir.join("zeros.work")).unwrap().len(), 8000);
                assert!(matches!(frozen, Column::Mapped { .. }));
            }
        }
        let path = spill.path().to_path_buf();
        drop(spill);
        assert!(!path.exists());
    }
}
