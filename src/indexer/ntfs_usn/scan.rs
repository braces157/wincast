use super::{
    IOCTL_BUF_SIZE, discover_ntfs_volumes,
    record::{decode_utf16le_into, visit_usn_records},
    volume::{OwnedHandle, open_volume_handle, query_root_frn, query_usn_journal},
};
use crate::indexer::arena::{FileArena, VolumeCursor};
use crate::indexer::walker::should_skip_walk_entry_with_excludes;
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{ERROR_HANDLE_EOF, GetLastError};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0};

const DEFAULT_NTFS_ROOT_FRN: u64 = 0x0005_0000_0000_0005;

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
