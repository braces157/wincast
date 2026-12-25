//! Lists of numbers that are either in memory or part of a mapped file.

use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::ops::{Deref, Range};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::Arc;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_WRITECOPY, UnmapViewOfFile, VirtualProtect,
};
use windows::core::PCWSTR;

pub(super) const PAGE_BYTES: usize = 4_096;

/// # Safety
/// Every pattern of bits must be a valid value, and there must be no padding.
pub(super) unsafe trait Plain: Copy + 'static {}

// SAFETY: Numbers have no padding and no invalid values.
unsafe impl Plain for u8 {}
unsafe impl Plain for u32 {}
unsafe impl Plain for u64 {}

pub(super) fn as_bytes<T: Plain>(list: &[T]) -> &[u8] {
    // SAFETY: `Plain` types have no padding, so all of their bytes can be read.
    unsafe { std::slice::from_raw_parts(list.as_ptr().cast(), std::mem::size_of_val(list)) }
}

/// A file that shows up in memory. Windows loads the parts that are read and drops them again
/// when it needs the room, so the file takes up no memory of its own.
pub(super) struct MappedFile {
    start: NonNull<u8>,
    len: usize,
    /// Keeps others from changing the file.
    _file: File,
}

// SAFETY: The file is only read. A `Column` that changes something gets its own copy of the page.
unsafe impl Send for MappedFile {}
unsafe impl Sync for MappedFile {}

impl MappedFile {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        let len = usize::try_from(file.metadata()?.len())?;
        // SAFETY: The handle is valid. The view keeps the section alive after its handle is closed.
        let view = unsafe {
            let handle = HANDLE(file.as_raw_handle());
            let section = CreateFileMappingW(handle, None, PAGE_READONLY, 0, 0, PCWSTR::null())?;
            let view = MapViewOfFile(section, FILE_MAP_READ, 0, 0, 0);
            let _ = CloseHandle(section);
            view
        };
        let start = NonNull::new(view.Value.cast()).context("map the index file")?;
        Ok(Self {
            start,
            len,
            _file: file,
        })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: The view is this long, and nobody can write to the file while it is open.
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.len) }
    }
}

impl Drop for MappedFile {
    fn drop(&mut self) {
        let view = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: self.start.as_ptr().cast(),
        };
        // SAFETY: Every `Column` in this file holds a reference to it, so none is left.
        let _ = unsafe { UnmapViewOfFile(view) };
    }
}

/// A list that can be part of a mapped file. Changes never reach the file.
pub(super) enum Column<T> {
    Memory(Vec<T>),
    File(FileColumn<T>),
}

pub(super) struct FileColumn<T> {
    start: NonNull<T>,
    len: usize,
    /// How long the list can get before it runs into the next one.
    room: usize,
    /// One bit for each page that may be written to.
    own_pages: Vec<u64>,
    _file: Arc<MappedFile>,
}

// SAFETY: Like a `Vec<T>`. No two columns share a page.
unsafe impl<T: Plain + Send> Send for FileColumn<T> {}
unsafe impl<T: Plain + Sync> Sync for FileColumn<T> {}

impl<T> Default for Column<T> {
    fn default() -> Self {
        Self::Memory(Vec::new())
    }
}

impl<T> From<Vec<T>> for Column<T> {
    fn from(list: Vec<T>) -> Self {
        Self::Memory(list)
    }
}

impl<T: Plain> Deref for Column<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        match self {
            Self::Memory(list) => list,
            // SAFETY: `from_file` checked that the list is inside the file.
            Self::File(part) => unsafe {
                std::slice::from_raw_parts(part.start.as_ptr(), part.len)
            },
        }
    }
}

impl<T: Plain> Column<T> {
    /// The list that starts at byte `at` of the file, on a page of its own.
    pub(super) fn from_file(
        file: &Arc<MappedFile>,
        at: usize,
        len: usize,
        room: usize,
    ) -> Option<Self> {
        let end = room.checked_mul(size_of::<T>())?.checked_add(at)?;
        if len > room || end > file.len || !at.is_multiple_of(PAGE_BYTES) {
            return None;
        }
        // SAFETY: `at` is inside the file. Pages are aligned for every number.
        let start = unsafe { file.start.add(at) }.cast();
        Some(Self::File(FileColumn {
            start,
            len,
            room,
            own_pages: Vec::new(),
            _file: Arc::clone(file),
        }))
    }

    pub(super) fn is_in_file(&self) -> bool {
        matches!(self, Self::File(_))
    }

    /// How many bytes of the file were copied to memory because something in them changed.
    pub(super) fn changed_bytes(&self) -> usize {
        match self {
            Self::Memory(_) => 0,
            Self::File(part) => {
                let pages = part.own_pages.iter().map(|word| word.count_ones() as usize);
                pages.sum::<usize>() * PAGE_BYTES
            }
        }
    }

    pub(super) fn edit(&mut self, at: usize) -> &mut T {
        self.own(at..at + 1);
        match self {
            Self::Memory(list) => &mut list[at],
            Self::File(part) => {
                assert!(at < part.len);
                // SAFETY: `at` is inside the list, and `own` made its page writable.
                unsafe { &mut *part.start.as_ptr().add(at) }
            }
        }
    }

    pub(super) fn push(&mut self, value: T) {
        self.extend(&[value]);
    }

    pub(super) fn extend(&mut self, values: &[T]) {
        self.own(self.len()..self.len() + values.len());
        match self {
            Self::Memory(list) => list.extend_from_slice(values),
            Self::File(part) => {
                // SAFETY: `own` checked that there is room and made the pages writable.
                unsafe {
                    let end = part.start.as_ptr().add(part.len);
                    end.copy_from_nonoverlapping(values.as_ptr(), values.len());
                }
                part.len += values.len();
            }
        }
    }

    /// Makes room for `extra` more. A list in memory grows by a little instead of doubling.
    pub(super) fn grow_gently(&mut self, extra: usize) {
        if let Self::Memory(list) = self
            && list.capacity() - list.len() < extra
        {
            list.reserve_exact(extra.max(list.len() / 32).max(1_024));
        }
    }

    /// Prepares a range for writing. Moves the list to memory if it cannot stay in the file.
    fn own(&mut self, range: Range<usize>) {
        if let Self::File(part) = self
            && !part.own(range)
        {
            *self = Self::Memory(self.to_vec());
        }
    }
}

impl<T: Plain> FileColumn<T> {
    fn own(&mut self, range: Range<usize>) -> bool {
        if range.end > self.room {
            return false;
        }
        let bytes = range.start * size_of::<T>()..range.end * size_of::<T>();
        for page in bytes.start / PAGE_BYTES..bytes.end.div_ceil(PAGE_BYTES) {
            let (word, bit) = (page / 64, 1 << (page % 64));
            if self.own_pages.len() <= word {
                self.own_pages.resize(word + 1, 0);
            }
            if self.own_pages[word] & bit != 0 {
                continue;
            }
            let mut before = PAGE_PROTECTION_FLAGS::default();
            // SAFETY: The page belongs to this column alone. Windows copies it on the first write.
            let done = unsafe {
                let start = self.start.as_ptr().cast::<u8>().add(page * PAGE_BYTES);
                VirtualProtect(start.cast(), PAGE_BYTES, PAGE_WRITECOPY, &mut before)
            };
            if done.is_err() {
                return false;
            }
            self.own_pages[word] |= bit;
        }
        true
    }
}
