use super::{
    IOCTL_BUF_SIZE, UsnRecord,
    apply::apply_paired_rename,
    apply_usn_record,
    record::{decode_utf16le, visit_usn_records},
    volume::{OwnedHandle, open_volume_handle},
};
use crate::indexer::arena::{FileArena, VolumeCursor};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{
    ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE, GetLastError,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0, USN_REASON_FILE_CREATE,
    USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};

pub fn spawn_usn_journal_watchers(
    cursors: Vec<VolumeCursor>,
    arena: Arc<RwLock<FileArena>>,
    stop: Arc<AtomicBool>,
    rebuild_requested: Arc<AtomicBool>,
) -> Vec<JoinHandle<()>> {
    watch_with_rebuild_callback(
        cursors,
        arena,
        stop,
        Arc::new(move || {
            rebuild_requested.store(true, Ordering::Release);
        }),
    )
}

pub(in crate::indexer) fn watch_with_rebuild_callback(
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
            let err = unsafe { GetLastError() };
            if matches!(err, ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_ENTRY_DELETED) {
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
