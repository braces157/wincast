use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetFileInformationByHandle, GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0,
    READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0, USN_REASON_CLOSE, USN_REASON_FILE_CREATE,
    USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};
use windows::core::PCWSTR;

use crate::indexer::arena::{FileArena, VolumeCursor};

const DRIVE_FIXED: u32 = 3;
const IOCTL_BUF_SIZE: usize = 64 * 1024;
const DEFAULT_NTFS_ROOT_FRN: u64 = 0x0005_0000_0000_0005;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnRecord {
    pub frn: u64,
    pub parent_frn: u64,
    pub usn: i64,
    pub reason: u32,
    pub attributes: u32,
    pub name: String,
}

impl UsnRecord {
    pub fn is_dir(&self) -> bool {
        (self.attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
    }
}

pub fn discover_ntfs_volumes() -> Vec<char> {
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for bit in 0..26u8 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit) as char;
        let root = to_wide_null(&format!("{letter}:\\"));
        // SAFETY: `root` is NUL-terminated UTF-16.
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
            continue;
        }
        let mut fs_name = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root.as_ptr()),
                None,
                None,
                None,
                None,
                Some(&mut fs_name),
            )
        };
        if ok.is_ok() {
            let len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
            let fs = String::from_utf16_lossy(&fs_name[..len]);
            if fs.eq_ignore_ascii_case("NTFS") {
                out.push(letter);
            }
        }
    }
    out
}

pub fn scan_all_ntfs_volumes(stop: &Arc<AtomicBool>) -> Result<(FileArena, Vec<char>)> {
    let volumes = discover_ntfs_volumes();
    if volumes.is_empty() {
        return Err(anyhow!("no fixed NTFS volumes found"));
    }

    let mut arena = FileArena::with_capacity(250_000);
    let mut indexed_vols = Vec::new();

    for (idx, &letter) in volumes.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let vol_id = idx.min(254) as u8;
        if let Ok(cursor) = scan_single_ntfs_volume(letter, vol_id, &mut arena, stop) {
            arena.cursors.push(cursor);
            indexed_vols.push(letter);
        }
    }

    if indexed_vols.is_empty() {
        return Err(anyhow!(
            "cannot open any NTFS volume for MFT/USN enumeration (Administrator privileges required)"
        ));
    }

    Ok((arena, indexed_vols))
}

fn scan_single_ntfs_volume(
    letter: char,
    volume_id: u8,
    arena: &mut FileArena,
    stop: &Arc<AtomicBool>,
) -> Result<VolumeCursor> {
    let vol_handle = open_volume_handle(letter)?;
    let _guard = OwnedHandle(vol_handle);

    let journal = query_usn_journal(vol_handle)?;
    let root_frn = query_root_frn(letter).unwrap_or(DEFAULT_NTFS_ROOT_FRN);
    arena.add_root(&format!("{letter}:\\"), volume_id, Some(root_frn));

    let mut med = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: journal.NextUsn,
    };
    let mut buf = vec![0u8; IOCTL_BUF_SIZE];
    let mut pending_parents: Vec<(u8, u64, u64)> = Vec::new();

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let mut bytes_returned = 0u32;
        // SAFETY: `med` and `buf` are valid for the exact byte sizes passed to `DeviceIoControl`.
        let res = unsafe {
            DeviceIoControl(
                vol_handle,
                FSCTL_ENUM_USN_DATA,
                Some(&med as *const MFT_ENUM_DATA_V0 as *const c_void),
                std::mem::size_of::<MFT_ENUM_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                buf.len() as u32,
                Some(&mut bytes_returned),
                None,
            )
        };
        if let Err(err) = res {
            if unsafe { GetLastError() } == ERROR_HANDLE_EOF {
                break;
            }
            return Err(err).with_context(|| format!("FSCTL_ENUM_USN_DATA failed on {letter}:"));
        }
        if bytes_returned < 8 {
            break;
        }
        let next_frn = u64::from_le_bytes(buf[..8].try_into().unwrap_or([0; 8]));
        let records = parse_usn_records_v2(&buf[8..bytes_returned as usize]);
        for rec in records {
            if rec.name.is_empty() || rec.name.starts_with('$') {
                continue;
            }
            arena.upsert_by_frn(volume_id, rec.frn, rec.parent_frn, &rec.name, rec.is_dir());
            pending_parents.push((volume_id, rec.frn, rec.parent_frn));
        }
        med.StartFileReferenceNumber = next_frn;
    }

    arena.resolve_unlinked_frns(&pending_parents);

    Ok(VolumeCursor {
        volume_id,
        drive_letter: letter as u8,
        journal_id: journal.UsnJournalID,
        next_usn: journal.NextUsn,
    })
}

pub fn spawn_usn_journal_watchers(
    cursors: Vec<VolumeCursor>,
    arena: Arc<RwLock<FileArena>>,
    stop: Arc<AtomicBool>,
    rebuild_requested: Arc<AtomicBool>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    for cursor in cursors {
        let arena_c = Arc::clone(&arena);
        let stop_c = Arc::clone(&stop);
        let rebuild_c = Arc::clone(&rebuild_requested);
        let h = thread::Builder::new()
            .name(format!("wincast-usn-{}", cursor.drive_letter as char))
            .spawn(move || {
                tail_usn_journal(cursor, arena_c, stop_c, rebuild_c);
            });
        if let Ok(handle) = h {
            handles.push(handle);
        }
    }
    handles
}

fn tail_usn_journal(
    cursor: VolumeCursor,
    arena: Arc<RwLock<FileArena>>,
    stop: Arc<AtomicBool>,
    rebuild_requested: Arc<AtomicBool>,
) {
    let letter = cursor.drive_letter as char;
    let Ok(vol_handle) = open_volume_handle(letter) else {
        return;
    };
    let _guard = OwnedHandle(vol_handle);

    let mut read_data = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: cursor.next_usn,
        ReasonMask: USN_REASON_FILE_CREATE
            | USN_REASON_FILE_DELETE
            | USN_REASON_RENAME_OLD_NAME
            | USN_REASON_RENAME_NEW_NAME
            | USN_REASON_CLOSE,
        ReturnOnlyOnClose: 0,
        Timeout: 5_000_000, // 500ms in 100ns units so stop flag is checked responsively
        BytesToWaitFor: 1,
        UsnJournalID: cursor.journal_id,
    };
    let mut buf = vec![0u8; IOCTL_BUF_SIZE];

    while !stop.load(Ordering::Relaxed) {
        let mut bytes_returned = 0u32;
        // SAFETY: `read_data` and `buf` are valid for the exact lengths passed.
        let res = unsafe {
            DeviceIoControl(
                vol_handle,
                FSCTL_READ_USN_JOURNAL,
                Some(&read_data as *const READ_USN_JOURNAL_DATA_V0 as *const c_void),
                std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                buf.len() as u32,
                Some(&mut bytes_returned),
                None,
            )
        };
        if res.is_err() {
            let err = unsafe { GetLastError() }.0;
            // ERROR_JOURNAL_NOT_ACTIVE (1179) or ERROR_JOURNAL_ENTRY_DELETED (1181)
            if err == 1179 || err == 1181 {
                rebuild_requested.store(true, Ordering::SeqCst);
                return;
            }
            thread::sleep(std::time::Duration::from_millis(500));
            continue;
        }
        if bytes_returned < 8 {
            continue;
        }
        let next_usn = i64::from_le_bytes(buf[..8].try_into().unwrap_or([0; 8]));
        read_data.StartUsn = next_usn;

        if bytes_returned > 8 {
            let records = parse_usn_records_v2(&buf[8..bytes_returned as usize]);
            if !records.is_empty()
                && let Ok(mut guard) = arena.write()
            {
                for rec in records {
                    apply_usn_record(&mut guard, cursor.volume_id, &rec);
                }
            }
        }
    }
}

pub fn apply_usn_record(arena: &mut FileArena, volume_id: u8, rec: &UsnRecord) {
    if rec.name.is_empty() || rec.name.starts_with('$') {
        return;
    }
    if (rec.reason & USN_REASON_FILE_DELETE) != 0 {
        arena.remove_by_frn(volume_id, rec.frn);
    } else if (rec.reason & (USN_REASON_FILE_CREATE | USN_REASON_RENAME_NEW_NAME)) != 0 {
        arena.upsert_by_frn(volume_id, rec.frn, rec.parent_frn, &rec.name, rec.is_dir());
    }
}

pub fn parse_usn_records_v2(buf: &[u8]) -> Vec<UsnRecord> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 60 <= buf.len() {
        let rec_len = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) as usize;
        if rec_len < 60 || off + rec_len > buf.len() {
            break;
        }
        let major = u16::from_le_bytes([buf[off + 4], buf[off + 5]]);
        if major == 2 {
            let frn = u64::from_le_bytes(buf[off + 8..off + 16].try_into().unwrap_or([0; 8]));
            let parent_frn = u64::from_le_bytes(buf[off + 16..off + 24].try_into().unwrap_or([0; 8]));
            let usn = i64::from_le_bytes(buf[off + 24..off + 32].try_into().unwrap_or([0; 8]));
            let reason = u32::from_le_bytes(buf[off + 40..off + 44].try_into().unwrap_or([0; 4]));
            let attributes = u32::from_le_bytes(buf[off + 52..off + 56].try_into().unwrap_or([0; 4]));
            let name_len = u16::from_le_bytes([buf[off + 56], buf[off + 57]]) as usize;
            let name_off = u16::from_le_bytes([buf[off + 58], buf[off + 59]]) as usize;

            let start = off.saturating_add(name_off);
            let end = start.saturating_add(name_len);
            if end <= off + rec_len {
                let units: Vec<u16> = buf[start..end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                out.push(UsnRecord {
                    frn,
                    parent_frn,
                    usn,
                    reason,
                    attributes,
                    name: String::from_utf16_lossy(&units),
                });
            }
        }
        off += rec_len;
    }
    out
}

fn open_volume_handle(letter: char) -> Result<HANDLE> {
    let path = to_wide_null(&format!(r"\\.\{letter}:"));
    // SAFETY: `path` is a valid NUL-terminated UTF-16 volume device path.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .with_context(|| format!(r"open volume \\.\{letter}:"))?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!(r"invalid handle for \\.\{letter}:"));
    }
    Ok(handle)
}

fn query_usn_journal(vol_handle: HANDLE) -> Result<USN_JOURNAL_DATA_V0> {
    let mut journal = USN_JOURNAL_DATA_V0::default();
    let mut bytes_returned = 0u32;
    // SAFETY: `journal` is valid writable storage for `USN_JOURNAL_DATA_V0`.
    unsafe {
        DeviceIoControl(
            vol_handle,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut journal as *mut USN_JOURNAL_DATA_V0 as *mut c_void),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&mut bytes_returned),
            None,
        )
    }
    .context("FSCTL_QUERY_USN_JOURNAL failed")?;
    Ok(journal)
}

fn query_root_frn(letter: char) -> Option<u64> {
    let root = to_wide_null(&format!("{letter}:\\"));
    // SAFETY: Opens directory handle with `FILE_FLAG_BACKUP_SEMANTICS` to read its file index.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(root.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;
    let _guard = OwnedHandle(handle);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    Some((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Handle is uniquely owned by this guard.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_usn_v2(frn: u64, parent_frn: u64, usn: i64, reason: u32, attrs: u32, name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let name_bytes = units.len() * 2;
        let rec_len = (60 + name_bytes + 7) & !7;
        let mut buf = vec![0u8; rec_len];
        buf[0..4].copy_from_slice(&(rec_len as u32).to_le_bytes());
        buf[4..6].copy_from_slice(&2u16.to_le_bytes());
        buf[8..16].copy_from_slice(&frn.to_le_bytes());
        buf[16..24].copy_from_slice(&parent_frn.to_le_bytes());
        buf[24..32].copy_from_slice(&usn.to_le_bytes());
        buf[40..44].copy_from_slice(&reason.to_le_bytes());
        buf[52..56].copy_from_slice(&attrs.to_le_bytes());
        buf[56..58].copy_from_slice(&(name_bytes as u16).to_le_bytes());
        buf[58..60].copy_from_slice(&60u16.to_le_bytes());
        for (i, u) in units.into_iter().enumerate() {
            buf[60 + i * 2..60 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        buf
    }

    #[test]
    fn parses_usn_v2_records_and_applies_create_rename_delete() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&build_usn_v2(10, 5, 100, USN_REASON_FILE_CREATE, FILE_ATTRIBUTE_DIRECTORY.0, "Dev"));
        raw.extend_from_slice(&build_usn_v2(11, 10, 108, USN_REASON_FILE_CREATE, 0, "app.rs"));
        let recs = parse_usn_records_v2(&raw);
        assert_eq!(recs.len(), 2);
        assert!(recs[0].is_dir() && recs[0].name == "Dev");
        assert!(!recs[1].is_dir() && recs[1].name == "app.rs");

        let mut arena = FileArena::new();
        arena.add_root(r"C:\", 0, Some(5));
        for r in &recs {
            apply_usn_record(&mut arena, 0, r);
        }
        assert_eq!(arena.search("app.rs", 10, || false)[0].path, r"C:\Dev\app.rs");

        let del = parse_usn_records_v2(&build_usn_v2(11, 10, 120, USN_REASON_FILE_DELETE, 0, "app.rs"));
        apply_usn_record(&mut arena, 0, &del[0]);
        assert!(arena.search("app.rs", 10, || false).is_empty());
    }
}
