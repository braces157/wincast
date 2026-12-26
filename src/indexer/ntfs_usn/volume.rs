use super::IOCTL_BUF_SIZE;
use super::file_table::{PAGE_BYTES, TableLayout};
use super::record::{decode_utf16le_into, u32_at, u64_at};
use crate::core::to_wide_null;
use anyhow::{Context, Result, anyhow, ensure};
use std::ffi::c_void;
use std::mem::offset_of;
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::{
    FILE_LINK_ENTRY_INFORMATION, FILE_LINKS_INFORMATION, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
    FILE_OPEN_REPARSE_POINT, FileHardLinkInformation, NtCreateFile, NtQueryInformationFile,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_HANDLE_EOF, ERROR_INVALID_PARAMETER, ERROR_JOURNAL_DELETE_IN_PROGRESS,
    ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE, HANDLE, OBJ_CASE_INSENSITIVE,
    STATUS_ACCESS_DENIED, UNICODE_STRING, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ACCESS_RIGHTS, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ,
    FILE_ID_BOTH_DIR_INFO, FILE_ID_DESCRIPTOR, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdBothDirectoryInfo, GetDriveTypeW,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetLogicalDrives,
    GetVolumeInformationW, OPEN_EXISTING, OpenFileById, ReadFile,
};
use windows::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK, OVERLAPPED};
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_GET_RETRIEVAL_POINTERS,
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0, NTFS_VOLUME_DATA_BUFFER,
    READ_USN_JOURNAL_DATA_V0, STARTING_VCN_INPUT_BUFFER, USN_JOURNAL_DATA_V0,
};
use windows::core::{PCWSTR, PWSTR};

const DRIVE_FIXED: u32 = 3;
const DEFAULT_ROOT_FRN: u64 = 0x0005_0000_0000_0005;
/// Enough for a file with as many names as NTFS allows, all of them as long as possible.
const NAMES_BYTES: usize = 1_024 * (size_of::<FILE_LINK_ENTRY_INFORMATION>() + 2 * 255);

/// What the journal of a volume covers at the moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::indexer) struct Journal {
    pub(super) id: u64,
    pub(super) first_usn: i64,
    pub(super) next_usn: i64,
}

#[derive(Debug)]
pub(in crate::indexer) enum ReadError {
    /// The journal was started anew, or it does not reach back this far any more.
    Lost,
    /// The volume cannot be read at the moment.
    Failed,
}

pub(in crate::indexer) struct FolderEntry {
    pub(super) frn: u64,
    pub(super) attributes: u32,
    pub(super) name: String,
}

/// The drives of the computer. Tests use an imitation.
pub(in crate::indexer) trait Disks: Send + Sync {
    /// The letters of all volumes that can be indexed.
    fn letters(&self) -> String;

    /// A number that changes when a drive comes or goes. Asking for it does not wake any drive.
    fn fingerprint(&self) -> u32;

    /// The volume is only held until this is dropped, so that a drive can be unplugged.
    fn open(&self, letter: char) -> Result<Box<dyn Volume>>;
}

pub(in crate::indexer) struct LocalDisks;

impl Disks for LocalDisks {
    fn letters(&self) -> String {
        discover_ntfs_volumes().into_iter().collect()
    }

    fn fingerprint(&self) -> u32 {
        // SAFETY: Takes no arguments.
        unsafe { GetLogicalDrives() }
    }

    fn open(&self, letter: char) -> Result<Box<dyn Volume>> {
        let path = format!(r"\\.\{letter}:");
        let handle = open(&path, FILE_GENERIC_READ.0, FILE_FLAGS_AND_ATTRIBUTES(0))?;
        Ok(Box::new(NtfsVolume { letter, handle }))
    }
}

/// What the index needs from a volume.
///
/// The answers begin with the number to go on from. The rest are whole records.
pub(in crate::indexer) trait Volume: Send {
    fn root_frn(&mut self) -> u64;

    fn journal(&mut self) -> Result<Journal>;

    /// Changes from `from` on whose reason is in `reasons`. No records means that there are no more.
    fn read_journal<'b>(
        &mut self,
        journal_id: u64,
        from: i64,
        reasons: u32,
        buf: &'b mut [u8],
    ) -> Result<&'b [u8], ReadError>;

    /// All files on the volume, from the number `from` on, each with one of its names.
    /// `None` at the end.
    fn read_files<'b>(&mut self, from: u64, buf: &'b mut [u8]) -> Result<Option<&'b [u8]>>;

    fn table_layout(&mut self) -> Result<TableLayout>;

    /// Reads what is on the disk itself, which can be a little behind. Whole pages only, or the
    /// end of the file table.
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> Result<()>;

    /// All names of a file as of now, in UTF-16, and the folders they are in.
    fn names_of(&mut self, frn: u64) -> Result<Vec<(u64, Vec<u8>)>>;

    fn read_folder(&mut self, frn: u64) -> Result<Vec<FolderEntry>>;

    /// Whether a folder has a file with this name right now. Its path may be different from the
    /// one in the index, which is still catching up.
    fn is_file(&mut self, folder: u64, name: &str) -> bool;
}

struct NtfsVolume {
    letter: char,
    handle: OwnedHandle,
}

impl NtfsVolume {
    /// Opens a file or folder. If it is a link, that is the link itself and not its target.
    fn open_by_number(&self, frn: u64, access: FILE_ACCESS_RIGHTS) -> Result<OwnedHandle> {
        let mut id = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            ..Default::default()
        };
        id.Anonymous.FileId = frn as i64;
        // SAFETY: The volume is open and `id` is complete.
        let file = unsafe {
            OpenFileById(
                self.handle.0,
                &id,
                access.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        }?;
        Ok(OwnedHandle(file))
    }
}

impl OwnedHandle {
    /// Runs a control code and returns how many bytes of `out` it filled.
    fn control<T>(&self, code: u32, input: Option<&T>, out: &mut [u8]) -> Result<usize> {
        let mut len = 0;
        // SAFETY: Both buffers are valid for exactly the lengths that are passed.
        unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.map(|input| std::ptr::from_ref(input).cast()),
                input.map_or(0, |input| size_of_val(input) as u32),
                Some(out.as_mut_ptr().cast()),
                out.len() as u32,
                Some(&mut len),
                None,
            )
        }?;
        Ok((len as usize).min(out.len()))
    }
}

impl Volume for NtfsVolume {
    fn root_frn(&mut self) -> u64 {
        let root = open(
            &format!("{}:\\", self.letter),
            0,
            FILE_FLAG_BACKUP_SEMANTICS,
        );
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        match root {
            // SAFETY: The handle is open and `info` can be written to.
            Ok(root) if unsafe { GetFileInformationByHandle(root.0, &mut info) }.is_ok() => {
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)
            }
            _ => DEFAULT_ROOT_FRN,
        }
    }

    fn journal(&mut self) -> Result<Journal> {
        let mut answer = [0; size_of::<USN_JOURNAL_DATA_V0>()];
        let len = self
            .handle
            .control(FSCTL_QUERY_USN_JOURNAL, None::<&()>, &mut answer)
            .with_context(|| format!("look up the journal of {}:", self.letter))?;
        let number = |at: usize| u64_at(&answer[..len], at).context("the answer is too short");
        Ok(Journal {
            id: number(offset_of!(USN_JOURNAL_DATA_V0, UsnJournalID))?,
            first_usn: number(offset_of!(USN_JOURNAL_DATA_V0, FirstUsn))? as i64,
            next_usn: number(offset_of!(USN_JOURNAL_DATA_V0, NextUsn))? as i64,
        })
    }

    fn read_journal<'b>(
        &mut self,
        journal_id: u64,
        from: i64,
        reasons: u32,
        buf: &'b mut [u8],
    ) -> Result<&'b [u8], ReadError> {
        let request = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: from,
            ReasonMask: reasons,
            UsnJournalID: journal_id,
            ..Default::default()
        };
        match self
            .handle
            .control(FSCTL_READ_USN_JOURNAL, Some(&request), buf)
        {
            Ok(len) => Ok(&buf[..len]),
            Err(err) => Err(match win32_error(&err) {
                Some(
                    ERROR_JOURNAL_ENTRY_DELETED
                    | ERROR_JOURNAL_NOT_ACTIVE
                    | ERROR_JOURNAL_DELETE_IN_PROGRESS
                    | ERROR_INVALID_PARAMETER,
                ) => ReadError::Lost,
                _ => ReadError::Failed,
            }),
        }
    }

    fn read_files<'b>(&mut self, from: u64, buf: &'b mut [u8]) -> Result<Option<&'b [u8]>> {
        let request = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: from,
            LowUsn: 0,
            // Also those that change while they are read. The journal brings them up to date.
            HighUsn: i64::MAX,
        };
        match self
            .handle
            .control(FSCTL_ENUM_USN_DATA, Some(&request), buf)
        {
            Ok(len) => Ok(Some(&buf[..len])),
            Err(err) if win32_error(&err) == Some(ERROR_HANDLE_EOF) => Ok(None),
            Err(err) => Err(err).with_context(|| format!("read the files of {}:", self.letter)),
        }
    }

    fn table_layout(&mut self) -> Result<TableLayout> {
        let mut answer = [0; size_of::<NTFS_VOLUME_DATA_BUFFER>()];
        let volume = &self.handle;
        volume.control(FSCTL_GET_NTFS_VOLUME_DATA, None::<&()>, &mut answer)?;
        let cluster_bytes = offset_of!(NTFS_VOLUME_DATA_BUFFER, BytesPerCluster);
        let cluster_bytes = u64::from(u32_at(&answer, cluster_bytes).unwrap_or(0));
        let record_bytes = offset_of!(NTFS_VOLUME_DATA_BUFFER, BytesPerFileRecordSegment);
        let record_bytes = u32_at(&answer, record_bytes).unwrap_or(0) as usize;
        let len = offset_of!(NTFS_VOLUME_DATA_BUFFER, MftValidDataLength);
        let mut left = u64_at(&answer, len).unwrap_or(0);
        ensure!(
            record_bytes.is_power_of_two()
                && record_bytes <= PAGE_BYTES
                && cluster_bytes > 0
                && cluster_bytes.is_multiple_of(record_bytes as u64)
                && left > 0,
            "an unusual file table"
        );

        let path = format!(r"{}:\$MFT", self.letter);
        let table = open(&path, FILE_READ_ATTRIBUTES.0, FILE_FLAGS_AND_ATTRIBUTES(0))?;
        let mut answer = vec![0; IOCTL_BUF_SIZE];
        let start = STARTING_VCN_INPUT_BUFFER::default();
        let len = table.control(FSCTL_GET_RETRIEVAL_POINTERS, Some(&start), &mut answer)?;
        // How many parts there are and where the first one begins in the table. Then where each
        // one ends in the table, and where it is on the volume.
        let numbers = answer[..len].as_chunks::<8>().0.iter().skip(1);
        let mut numbers = numbers.map(|number| u64::from_le_bytes(*number));
        let mut begin = numbers.next().context("the answer is too short")?;
        let mut parts = Vec::new();
        while left > 0 {
            let part = numbers.next().zip(numbers.next());
            let (end, place) = part.context("a part of the file table is missing")?;
            let bytes = end.checked_sub(begin).filter(|clusters| *clusters > 0);
            let bytes = bytes.and_then(|clusters| clusters.checked_mul(cluster_bytes));
            let start = place.checked_mul(cluster_bytes);
            let (bytes, start) = bytes.zip(start).context("a part is not on the disk")?;
            let bytes = bytes.min(left);
            parts.push(start..start + bytes);
            left -= bytes;
            begin = end;
        }
        Ok(TableLayout {
            record_bytes,
            parts,
        })
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> Result<()> {
        let mut place = OVERLAPPED::default();
        place.Anonymous.Anonymous.Offset = at as u32;
        place.Anonymous.Anonymous.OffsetHigh = (at >> 32) as u32;
        let mut len = 0;
        // SAFETY: The handle waits for the end of each read, so everything lives long enough.
        unsafe {
            ReadFile(
                self.handle.0,
                Some(&mut *buf),
                Some(&mut len),
                Some(&mut place),
            )
        }
        .with_context(|| format!("read the file table of {}:", self.letter))?;
        ensure!(
            len as usize == buf.len(),
            "a part of the file table is missing"
        );
        Ok(())
    }

    fn names_of(&mut self, frn: u64) -> Result<Vec<(u64, Vec<u8>)>> {
        let file = self.open_by_number(frn, FILE_READ_ATTRIBUTES)?;
        // Eight-byte items, because the answer must be aligned like that.
        let mut buf = vec![0u64; NAMES_BYTES / 8];
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: The handle is open and the buffer is as long as stated.
        unsafe {
            NtQueryInformationFile(
                file.0,
                &mut status,
                buf.as_mut_ptr().cast(),
                size_of_val(&*buf) as u32,
                FileHardLinkInformation,
            )
        }
        .ok()?;
        let entries = &bytes_of(&buf)[offset_of!(FILE_LINKS_INFORMATION, Entry)..];
        let names = chained(entries).map(|entry| {
            let start = offset_of!(FILE_LINK_ENTRY_INFORMATION, FileName);
            let letters = offset_of!(FILE_LINK_ENTRY_INFORMATION, FileNameLength);
            let len = 2 * u32_at(entry, letters)? as usize;
            let folder = offset_of!(FILE_LINK_ENTRY_INFORMATION, ParentFileId);
            Some((
                u64_at(entry, folder)?,
                entry.get(start..start + len)?.into(),
            ))
        });
        let names: Option<Vec<_>> = names.collect();
        names.context("the answer is damaged")
    }

    fn read_folder(&mut self, frn: u64) -> Result<Vec<FolderEntry>> {
        let folder = self.open_by_number(frn, FILE_LIST_DIRECTORY)?;
        let mut entries = Vec::new();
        // Eight-byte items, because the answer must be aligned like that.
        let mut buf = vec![0u64; 4 * 1_024];
        // SAFETY: The handle is open and the buffer is as long as stated.
        while unsafe {
            GetFileInformationByHandleEx(
                folder.0,
                FileIdBothDirectoryInfo,
                buf.as_mut_ptr().cast::<c_void>(),
                size_of_val(&*buf) as u32,
            )
        }
        .is_ok()
        {
            entries.extend(chained(bytes_of(&buf)).filter_map(|entry| {
                let start = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
                let len = u32_at(entry, offset_of!(FILE_ID_BOTH_DIR_INFO, FileNameLength))?;
                let mut name = String::new();
                decode_utf16le_into(entry.get(start..start + len as usize)?, &mut name);
                Some(FolderEntry {
                    frn: u64_at(entry, offset_of!(FILE_ID_BOTH_DIR_INFO, FileId))?,
                    attributes: u32_at(entry, offset_of!(FILE_ID_BOTH_DIR_INFO, FileAttributes))?,
                    name,
                })
            }));
        }
        Ok(entries)
    }

    fn is_file(&mut self, folder: u64, name: &str) -> bool {
        let Ok(folder) = self.open_by_number(folder, FILE_READ_ATTRIBUTES) else {
            return false;
        };
        let mut name: Vec<u16> = name.encode_utf16().collect();
        let len = size_of_val(&*name) as u16;
        let name = UNICODE_STRING {
            Length: len,
            MaximumLength: len,
            Buffer: PWSTR(name.as_mut_ptr()),
        };
        let place = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: folder.0,
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE,
            ..Default::default()
        };
        let mut file = HANDLE::default();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: The folder is open, and everything that `place` points to is still there.
        let result = unsafe {
            NtCreateFile(
                &mut file,
                FILE_READ_ATTRIBUTES,
                &place,
                &mut status,
                None,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_OPEN,
                FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
                None,
                0,
            )
        };
        if result.is_ok() {
            drop(OwnedHandle(file));
        }
        result.is_ok() || result == STATUS_ACCESS_DENIED
    }
}

fn bytes_of(items: &[u64]) -> &[u8] {
    // SAFETY: The same memory as plain bytes, which can have any value.
    unsafe { std::slice::from_raw_parts(items.as_ptr().cast(), size_of_val(items)) }
}

/// The entries of an answer in which each one begins with the distance to the next.
fn chained(answer: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = Some(answer);
    std::iter::from_fn(move || {
        let entry = rest.take()?;
        let next = u32_at(entry, 0)? as usize;
        rest = entry.get(next..).filter(|_| next > 0);
        Some(entry)
    })
}

fn win32_error(err: &anyhow::Error) -> Option<WIN32_ERROR> {
    WIN32_ERROR::from_error(err.downcast_ref::<windows::core::Error>()?)
}

fn open(path: &str, access: u32, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Result<OwnedHandle> {
    let wide = to_wide_null(path);
    // SAFETY: `wide` is a NUL-terminated path.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    };
    let handle = handle.with_context(|| format!("open {path}"))?;
    match handle.is_invalid() {
        true => Err(anyhow!("invalid handle for {path}")),
        false => Ok(OwnedHandle(handle)),
    }
}

pub fn discover_ntfs_volumes() -> Vec<char> {
    let mask = LocalDisks.fingerprint();
    let letters = (0..26u8).filter(|bit| mask & (1 << bit) != 0);
    letters
        .map(|bit| char::from(b'A' + bit))
        .filter(|letter| is_fixed_ntfs(*letter))
        .collect()
}

fn is_fixed_ntfs(letter: char) -> bool {
    let root = to_wide_null(&format!("{letter}:\\"));
    let root = PCWSTR(root.as_ptr());
    let mut name = [0u16; 32];
    // SAFETY: `root` is a NUL-terminated path and `name` can be written to.
    let is_fixed = unsafe {
        GetDriveTypeW(root) == DRIVE_FIXED
            && GetVolumeInformationW(root, None, None, None, None, Some(&mut name)).is_ok()
    };
    is_fixed && String::from_utf16_lossy(&name).starts_with("NTFS\0")
}

struct OwnedHandle(HANDLE);

// SAFETY: A handle can be used from any thread.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: Nobody else owns this handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
