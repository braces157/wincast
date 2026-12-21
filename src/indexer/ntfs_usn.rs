use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_HANDLE_EOF, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetFileInformationByHandle, GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0,
    READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};
use windows::core::PCWSTR;

use crate::indexer::arena::{FileArena, VolumeCursor};
use crate::indexer::walker::should_skip_walk_entry_with_excludes;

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
            let len = fs_name
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(fs_name.len());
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

    let mut arena = FileArena::with_capacity(64_000);
    arena.begin_ntfs_bulk_load();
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

    arena.finalize_ntfs();
    Ok((arena, indexed_vols))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectoryState {
    Unvisited,
    Visiting,
    Keep,
    Excluded,
}

struct DirRecord {
    frn: u64,
    parent_frn: u64,
    name_off: u32,
    name_len: u16,
    excluded_self: bool,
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
    let root_idx = arena.add_root(&format!("{letter}:\\"), volume_id, Some(root_frn));

    let mut buf = vec![0u8; IOCTL_BUF_SIZE];

    // Pass 1: enumerate DIRECTORIES ONLY (~5-8% of MFT) to build an exact, order-independent
    // exclusion tree. Because MFT records arrive in arbitrary FRN order, resolving directories
    // first guarantees every descendant of Windows/WinSxS/AppData/node_modules/.git/etc. is
    // rejected before a single excluded file is ever allocated in Pass 2.
    let mut dirs: Vec<DirRecord> = Vec::new();
    let mut dir_names: Vec<u8> = Vec::new();
    let mut dir_pos_by_frn: HashMap<u64, usize> = HashMap::new();
    let mut name_buf = String::new();

    let mut med = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: 0,
        LowUsn: 0,
        HighUsn: journal.NextUsn,
    };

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
            return Err(err)
                .with_context(|| format!("FSCTL_ENUM_USN_DATA pass 1 failed on {letter}:"));
        }
        if !(8..=buf.len()).contains(&(bytes_returned as usize)) {
            return Err(anyhow!("invalid MFT response length"));
        }
        let next_frn = u64::from_le_bytes(buf[..8].try_into().unwrap_or([0; 8]));
        visit_usn_records(
            &buf[8..bytes_returned as usize],
            |frn, parent_frn, _usn, _reason, attributes, raw_name| {
                if (attributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0 || frn == root_frn {
                    return;
                }
                decode_utf16le_into(raw_name, &mut name_buf);
                let name = name_buf.as_str();
                if name.is_empty() || name == "." || name == ".." {
                    return;
                }
                let excluded_self = name.starts_with('$')
                    || should_skip_walk_entry_with_excludes(name, attributes, true, &[]);
                let name_off = dir_names.len() as u32;
                let name_len = name.len().min(u16::MAX as usize) as u16;
                if !excluded_self {
                    dir_names.extend_from_slice(&name.as_bytes()[..name_len as usize]);
                }
                let pos = dirs.len();
                dirs.push(DirRecord {
                    frn,
                    parent_frn,
                    name_off,
                    name_len: if excluded_self { 0 } else { name_len },
                    excluded_self,
                });
                dir_pos_by_frn.insert(frn, pos);
            },
        )?;
        med.StartFileReferenceNumber = next_frn;
    }

    // Resolve keep/exclude and depth for every directory via iterative memoized walk.
    let mut state = vec![DirectoryState::Unvisited; dirs.len()];
    let mut depths = vec![0u8; dirs.len()];
    let mut chain: Vec<usize> = Vec::with_capacity(64);
    for start in 0..dirs.len() {
        if state[start] != DirectoryState::Unvisited {
            continue;
        }
        chain.clear();
        let mut cur = start;
        let (resolved_state, base_depth) = loop {
            if dirs[cur].excluded_self {
                break (DirectoryState::Excluded, 0u8);
            }
            state[cur] = DirectoryState::Visiting;
            chain.push(cur);
            let pfrn = dirs[cur].parent_frn;
            if pfrn == root_frn {
                break (DirectoryState::Keep, 0u8);
            }
            let Some(&ppos) = dir_pos_by_frn.get(&pfrn) else {
                // Parent does not exist or was never rooted under this volume.
                break (DirectoryState::Excluded, 0u8);
            };
            match state[ppos] {
                DirectoryState::Unvisited => {
                    if chain.len() >= 95 {
                        break (DirectoryState::Excluded, 0u8);
                    }
                    cur = ppos;
                }
                DirectoryState::Keep => break (DirectoryState::Keep, depths[ppos]),
                _ => break (DirectoryState::Excluded, 0u8),
            }
        };
        if resolved_state == DirectoryState::Keep {
            let mut d = base_depth;
            for &pos in chain.iter().rev() {
                d = d.saturating_add(1);
                state[pos] = DirectoryState::Keep;
                depths[pos] = d;
            }
        } else {
            for &pos in &chain {
                state[pos] = DirectoryState::Excluded;
            }
        }
    }

    // Insert surviving directories in ascending depth order so parents always precede children.
    let mut kept_dirs: Vec<usize> = (0..dirs.len())
        .filter(|&i| state[i] == DirectoryState::Keep)
        .collect();
    kept_dirs.sort_unstable_by_key(|&i| depths[i]);

    let mut dir_arena_idx: HashMap<u64, u32> = HashMap::with_capacity(kept_dirs.len() + 1);
    dir_arena_idx.insert(root_frn, root_idx);
    for pos in kept_dirs {
        let rec = &dirs[pos];
        let Some(&parent_idx) = dir_arena_idx.get(&rec.parent_frn) else {
            continue;
        };
        let start = rec.name_off as usize;
        let end = start + rec.name_len as usize;
        let name = std::str::from_utf8(&dir_names[start..end]).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let idx = arena.add_ntfs_node(parent_idx, name, true, depths[pos], volume_id, rec.frn);
        dir_arena_idx.insert(rec.frn, idx);
    }

    // Drop Pass 1 directory tables immediately before Pass 2 to minimize peak RAM.
    drop(dirs);
    drop(dir_names);
    drop(dir_pos_by_frn);
    drop(state);
    drop(depths);

    // Pass 2: stream FILES ONLY directly into the arena. Any file whose parent directory is
    // absent from `dir_arena_idx` belongs to an excluded or orphaned subtree and is skipped
    // with zero allocations.
    med.StartFileReferenceNumber = 0;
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
            return Err(err)
                .with_context(|| format!("FSCTL_ENUM_USN_DATA pass 2 failed on {letter}:"));
        }
        if !(8..=buf.len()).contains(&(bytes_returned as usize)) {
            return Err(anyhow!("invalid MFT response length"));
        }
        let next_frn = u64::from_le_bytes(buf[..8].try_into().unwrap_or([0; 8]));
        visit_usn_records(
            &buf[8..bytes_returned as usize],
            |frn, parent_frn, _usn, _reason, attributes, raw_name| {
                if (attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                    return;
                }
                let Some(&parent_idx) = dir_arena_idx.get(&parent_frn) else {
                    return;
                };
                decode_utf16le_into(raw_name, &mut name_buf);
                let name = name_buf.as_str();
                if name.is_empty() || name == "." || name == ".." || name.starts_with('$') {
                    return;
                }
                if should_skip_walk_entry_with_excludes(name, attributes, false, &[]) {
                    return;
                }
                let depth = arena.node_depth(parent_idx).saturating_add(1);
                arena.add_ntfs_node(parent_idx, name, false, depth, volume_id, frn);
            },
        )?;
        med.StartFileReferenceNumber = next_frn;
    }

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
    request_rebuild: Arc<dyn Fn() + Send + Sync>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    for cursor in cursors {
        let arena_c = Arc::clone(&arena);
        let stop_c = Arc::clone(&stop);
        let rebuild_c = Arc::clone(&request_rebuild);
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
    request_rebuild: Arc<dyn Fn() + Send + Sync>,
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
            | USN_REASON_RENAME_NEW_NAME,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 0,
        UsnJournalID: cursor.journal_id,
    };
    let mut buf = vec![0u8; IOCTL_BUF_SIZE];
    let mut pending_renames: HashMap<u64, (u64, String)> = HashMap::new();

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
                request_rebuild();
                return;
            }
            thread::sleep(Duration::from_millis(500));
            continue;
        }
        if !(8..=buf.len()).contains(&(bytes_returned as usize)) {
            request_rebuild();
            return;
        }
        let next_usn = i64::from_le_bytes(buf[..8].try_into().unwrap_or([0; 8]));

        let mut had_records = false;
        if bytes_returned > 8 {
            let mut ops: Vec<TailUsnOp> = Vec::new();
            if visit_usn_records(
                &buf[8..bytes_returned as usize],
                |frn, parent_frn, usn, reason, attributes, raw_name| {
                    had_records = true;
                    if frn == parent_frn {
                        return;
                    }
                    let is_delete = (reason & USN_REASON_FILE_DELETE) != 0;
                    let is_old_rename = (reason & USN_REASON_RENAME_OLD_NAME) != 0;
                    let is_new_rename = (reason & USN_REASON_RENAME_NEW_NAME) != 0;
                    let is_create = (reason & USN_REASON_FILE_CREATE) != 0;
                    if !is_delete && !is_old_rename && !is_new_rename && !is_create {
                        return;
                    }
                    if is_delete {
                        pending_renames.remove(&frn);
                        ops.push(TailUsnOp::Record(UsnRecord {
                            frn,
                            parent_frn,
                            usn,
                            reason,
                            attributes,
                            name: decode_utf16le(raw_name),
                        }));
                        return;
                    }
                    if is_old_rename && !is_new_rename {
                        let name = decode_utf16le(raw_name);
                        if !name.is_empty() && name != "." && name != ".." {
                            pending_renames.insert(frn, (parent_frn, name));
                        }
                        return;
                    }
                    if is_new_rename {
                        let name = decode_utf16le(raw_name);
                        if let Some((old_parent_frn, old_name)) = pending_renames.remove(&frn) {
                            ops.push(TailUsnOp::Rename {
                                frn,
                                old_parent_frn,
                                old_name,
                                new_parent_frn: parent_frn,
                                new_name: name,
                                attributes,
                                is_dir: (attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0,
                            });
                            return;
                        }
                        ops.push(TailUsnOp::Record(UsnRecord {
                            frn,
                            parent_frn,
                            usn,
                            reason,
                            attributes,
                            name,
                        }));
                        return;
                    }
                    pending_renames.remove(&frn);
                    ops.push(TailUsnOp::Record(UsnRecord {
                        frn,
                        parent_frn,
                        usn,
                        reason,
                        attributes,
                        name: decode_utf16le(raw_name),
                    }));
                },
            )
            .is_err()
            {
                // Discard this batch and its pending renames without skipping a corrupt record.
                request_rebuild();
                return;
            }

            if !ops.is_empty()
                && let Ok(mut guard) = arena.write()
            {
                for op in ops {
                    match op {
                        TailUsnOp::Record(rec) => {
                            apply_usn_record(&mut guard, cursor.volume_id, &rec);
                        }
                        TailUsnOp::Rename {
                            frn,
                            old_parent_frn,
                            old_name,
                            new_parent_frn,
                            new_name,
                            attributes,
                            is_dir,
                        } => {
                            apply_paired_rename(
                                &mut guard,
                                cursor.volume_id,
                                frn,
                                old_parent_frn,
                                &old_name,
                                new_parent_frn,
                                &new_name,
                                attributes,
                                is_dir,
                            );
                        }
                    }
                }
            }
        }
        read_data.StartUsn = next_usn;
        if !had_records {
            thread::sleep(Duration::from_millis(250));
        }
    }
}

enum TailUsnOp {
    Record(UsnRecord),
    Rename {
        frn: u64,
        old_parent_frn: u64,
        old_name: String,
        new_parent_frn: u64,
        new_name: String,
        attributes: u32,
        is_dir: bool,
    },
}

#[allow(clippy::too_many_arguments)]
fn apply_paired_rename(
    arena: &mut FileArena,
    volume_id: u8,
    frn: u64,
    old_parent_frn: u64,
    old_name: &str,
    new_parent_frn: u64,
    new_name: &str,
    attributes: u32,
    is_dir: bool,
) {
    let skip_new = new_name.is_empty()
        || new_name == "."
        || new_name == ".."
        || new_name.starts_with('$')
        || !arena.contains_frn(volume_id, new_parent_frn)
        || should_skip_walk_entry_with_excludes(new_name, attributes, is_dir, &[]);
    if skip_new {
        if !arena.remove_by_frn(volume_id, frn) && !is_dir {
            arena.remove_by_parent_frn_and_name(volume_id, old_parent_frn, old_name);
        }
        return;
    }
    // Only bulk-loaded files lack an FRN mapping. A directory entering the
    // indexed tree needs a mapping even if its old parent was never indexed.
    if is_dir
        || !arena.rename_file_by_parent_frn(
            volume_id,
            old_parent_frn,
            old_name,
            new_parent_frn,
            new_name,
        )
    {
        arena.upsert_by_frn(volume_id, frn, new_parent_frn, new_name, is_dir);
    }
}

pub fn apply_usn_record(arena: &mut FileArena, volume_id: u8, rec: &UsnRecord) {
    if rec.name.is_empty() || rec.name == "." || rec.name == ".." || rec.parent_frn == rec.frn {
        return;
    }
    if (rec.reason & USN_REASON_FILE_DELETE) != 0 {
        if !arena.remove_by_frn(volume_id, rec.frn) && !rec.is_dir() {
            arena.remove_by_parent_frn_and_name(volume_id, rec.parent_frn, &rec.name);
        }
        return;
    }
    if (rec.reason & (USN_REASON_FILE_CREATE | USN_REASON_RENAME_NEW_NAME)) == 0 {
        return;
    }
    let skip_entry = rec.name.starts_with('$')
        || !arena.contains_frn(volume_id, rec.parent_frn)
        || should_skip_walk_entry_with_excludes(&rec.name, rec.attributes, rec.is_dir(), &[]);
    if skip_entry {
        arena.remove_by_frn(volume_id, rec.frn);
        return;
    }
    arena.upsert_by_frn(volume_id, rec.frn, rec.parent_frn, &rec.name, rec.is_dir());
}

pub fn for_each_usn_record_v2(buf: &[u8], f: impl FnMut(u64, u64, i64, u32, u32, &[u8])) {
    let _ = visit_usn_records(buf, f);
}

fn visit_usn_records(
    mut buf: &[u8],
    mut f: impl FnMut(u64, u64, i64, u32, u32, &[u8]),
) -> Result<()> {
    const HEADER: usize = 60;
    while !buf.is_empty() {
        let header = buf.get(..HEADER).context("truncated USN v2 header")?;
        let len = u32::from_le_bytes(header[..4].try_into()?) as usize;
        let major = u16::from_le_bytes(header[4..6].try_into()?);
        if major != 2 || len < HEADER || len > buf.len() || !len.is_multiple_of(8) {
            return Err(anyhow!("invalid USN v2 record"));
        }
        let (record, rest) = buf.split_at(len);
        let name_len = u16::from_le_bytes(header[56..58].try_into()?) as usize;
        let offset = u16::from_le_bytes(header[58..60].try_into()?) as usize;
        if offset < HEADER
            || !offset.is_multiple_of(2)
            || !name_len.is_multiple_of(2)
            || name_len == 0
        {
            return Err(anyhow!("invalid USN filename range"));
        }
        let name = record
            .get(offset..offset + name_len)
            .context("truncated USN filename")?;
        f(
            u64::from_le_bytes(header[8..16].try_into()?),
            u64::from_le_bytes(header[16..24].try_into()?),
            i64::from_le_bytes(header[24..32].try_into()?),
            u32::from_le_bytes(header[40..44].try_into()?),
            u32::from_le_bytes(header[52..56].try_into()?),
            name,
        );
        buf = rest;
    }
    Ok(())
}

fn decode_utf16le_into(raw_bytes: &[u8], out: &mut String) {
    out.clear();
    let units = raw_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c));
    for decoded in char::decode_utf16(units) {
        out.push(decoded.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
}

fn decode_utf16le(raw_bytes: &[u8]) -> String {
    let mut out = String::with_capacity(raw_bytes.len() / 2);
    decode_utf16le_into(raw_bytes, &mut out);
    out
}

pub fn parse_usn_records_v2(buf: &[u8]) -> Vec<UsnRecord> {
    let mut out = Vec::new();
    if visit_usn_records(buf, |frn, parent_frn, usn, reason, attributes, raw_name| {
        out.push(UsnRecord {
            frn,
            parent_frn,
            usn,
            reason,
            attributes,
            name: decode_utf16le(raw_name),
        });
    })
    .is_err()
    {
        return Vec::new();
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

    fn build_usn_v2(
        frn: u64,
        parent_frn: u64,
        usn: i64,
        reason: u32,
        attrs: u32,
        name: &str,
    ) -> Vec<u8> {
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
        raw.extend_from_slice(&build_usn_v2(
            10,
            5,
            100,
            USN_REASON_FILE_CREATE,
            FILE_ATTRIBUTE_DIRECTORY.0,
            "Dev",
        ));
        raw.extend_from_slice(&build_usn_v2(
            11,
            10,
            108,
            USN_REASON_FILE_CREATE,
            0,
            "app.rs",
        ));
        let recs = parse_usn_records_v2(&raw);
        assert_eq!(recs.len(), 2);
        assert!(recs[0].is_dir() && recs[0].name == "Dev");
        assert!(!recs[1].is_dir() && recs[1].name == "app.rs");

        let mut arena = FileArena::new();
        arena.add_root(r"C:\", 0, Some(5));
        for r in &recs {
            apply_usn_record(&mut arena, 0, r);
        }
        assert_eq!(
            arena.search("app.rs", 10, || false)[0].path,
            r"C:\Dev\app.rs"
        );

        let del = parse_usn_records_v2(&build_usn_v2(
            11,
            10,
            120,
            USN_REASON_FILE_DELETE,
            0,
            "app.rs",
        ));
        apply_usn_record(&mut arena, 0, &del[0]);
        assert!(arena.search("app.rs", 10, || false).is_empty());
    }

    #[test]
    fn directory_move_from_excluded_parent_preserves_kind_and_frn() {
        let mut arena = FileArena::new();
        arena.add_root(r"C:\", 0, Some(5));
        apply_paired_rename(
            &mut arena,
            0,
            17,
            999,
            "old",
            5,
            "moved",
            FILE_ATTRIBUTE_DIRECTORY.0,
            true,
        );
        let id = arena.get_frn(0, 17).unwrap();
        assert_eq!(arena.reconstruct_path(id), r"C:\moved");
        assert!(arena.search("folder:moved", 1, || false)[0].is_dir);
        let child = arena.upsert_by_frn(0, 18, 17, "child", false);
        assert_eq!(arena.reconstruct_path(child), r"C:\moved\child");
    }

    #[test]
    fn rejects_malformed_usn_and_notify_records() {
        use crate::indexer::walker::parse_notify_buffer;
        let record = build_usn_v2(10, 5, 1, USN_REASON_FILE_CREATE, 0, "a");
        for n in 0..record.len() {
            assert!(parse_usn_records_v2(&record[..n]).is_empty());
        }
        for (field, bad) in [
            (0, 59u16),
            (0, 65),
            (4, 3),
            (56, 3),
            (56, 6),
            (58, 58),
            (58, 61),
        ] {
            let mut corrupt = record.clone();
            corrupt[field..field + 2].copy_from_slice(&bad.to_le_bytes());
            assert!(parse_usn_records_v2(&[&record[..], &corrupt].concat()).is_empty());
        }

        let notify = [0u8, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, b'x', 0, 0, 0];
        for n in 0..14 {
            assert!(parse_notify_buffer(&notify[..n]).is_empty());
        }
        for (field, bad) in [(0, 4), (0, 12), (0, 15), (0, 16), (0, 32), (8, 3), (8, 6)] {
            let mut corrupt = notify;
            corrupt[field] = bad;
            assert!(parse_notify_buffer(&corrupt).is_empty());
        }
    }
}
