use super::{
    join_child_path, policy::relative_path_has_skipped_dir, should_skip_walk_entry_with_excludes,
};
use crate::indexer::arena::FileArena;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use windows::Win32::Storage::FileSystem::{
    FILE_ACTION_ADDED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
};

pub(in crate::indexer) fn apply_watch_events(
    root_str: &str,
    volume_id: u8,
    extra_excludes: &[String],
    events: &[(u32, String)],
    arena: &Arc<RwLock<FileArena>>,
    dirty: &Arc<AtomicBool>,
    last_activity: &Arc<Mutex<Instant>>,
) {
    if events.is_empty() {
        return;
    }
    let prepared = prepare_watch_events(root_str, extra_excludes, events);
    if prepared.is_empty() {
        return;
    }
    let Ok(mut guard) = arena.write() else {
        return;
    };
    let mut pending_old: Option<String> = None;
    let mut changed = false;

    for event in prepared {
        match event {
            PreparedWatchEvent::Added { full, is_dir } => {
                if guard.upsert_by_path(&full, is_dir, volume_id).is_some() {
                    changed = true;
                }
            }
            PreparedWatchEvent::Removed { full } => {
                if guard.remove_by_path(&full) {
                    changed = true;
                }
            }
            PreparedWatchEvent::RenamedOld { full } => {
                pending_old = Some(full);
            }
            PreparedWatchEvent::RenamedNew { full, is_dir } => match (pending_old.take(), is_dir) {
                (Some(old), Some(is_dir)) => {
                    if guard.rename_by_path_changed(&old, &full, is_dir, volume_id) {
                        changed = true;
                    }
                }
                (Some(old), None) => {
                    if guard.remove_by_path(&old) {
                        changed = true;
                    }
                }
                (None, Some(is_dir)) => {
                    if guard.upsert_by_path(&full, is_dir, volume_id).is_some() {
                        changed = true;
                    }
                }
                (None, None) => {}
            },
        }
    }
    if changed {
        if let Ok(mut activity) = last_activity.lock() {
            *activity = Instant::now();
        }
        dirty.store(true, Ordering::Release);
    }
}

enum PreparedWatchEvent {
    Added { full: String, is_dir: bool },
    Removed { full: String },
    RenamedOld { full: String },
    RenamedNew { full: String, is_dir: Option<bool> },
}

fn prepare_watch_events(
    root_str: &str,
    extra_excludes: &[String],
    events: &[(u32, String)],
) -> Vec<PreparedWatchEvent> {
    let mut out = Vec::with_capacity(events.len());
    for (action, rel_path) in events {
        let rel_norm = rel_path.replace('/', "\\");
        let intermediate_excluded = relative_path_has_skipped_dir(&rel_norm, extra_excludes);
        if intermediate_excluded && *action != FILE_ACTION_RENAMED_NEW_NAME.0 {
            continue;
        }
        let full = join_child_path(root_str, &rel_norm);
        match *action {
            a if a == FILE_ACTION_ADDED.0 => {
                let (is_dir, attrs) = path_is_dir_and_attrs(Path::new(&full));
                if entry_is_excluded(&full, is_dir, attrs, extra_excludes) {
                    continue;
                }
                out.push(PreparedWatchEvent::Added { full, is_dir });
            }
            a if a == FILE_ACTION_REMOVED.0 => {
                out.push(PreparedWatchEvent::Removed { full });
            }
            a if a == FILE_ACTION_RENAMED_OLD_NAME.0 => {
                out.push(PreparedWatchEvent::RenamedOld { full });
            }
            a if a == FILE_ACTION_RENAMED_NEW_NAME.0 => {
                if intermediate_excluded {
                    out.push(PreparedWatchEvent::RenamedNew {
                        full: String::new(),
                        is_dir: None,
                    });
                    continue;
                }
                let (is_dir, attrs) = path_is_dir_and_attrs(Path::new(&full));
                let excluded = entry_is_excluded(&full, is_dir, attrs, extra_excludes);
                out.push(PreparedWatchEvent::RenamedNew {
                    full,
                    is_dir: (!excluded).then_some(is_dir),
                });
            }
            _ => {}
        }
    }
    out
}

fn path_is_dir_and_attrs(path: &Path) -> (bool, Option<u32>) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            let attrs = metadata.file_attributes();
            let is_dir = metadata.file_type().is_dir() || (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            return (is_dir, Some(attrs));
        }
    }
    (path.is_dir(), None)
}

fn entry_is_excluded(
    full: &str,
    is_dir: bool,
    attrs: Option<u32>,
    extra_excludes: &[String],
) -> bool {
    let name = full.rsplit(['\\', '/']).next().unwrap_or(full);
    let attrs = attrs.unwrap_or_else(|| {
        if is_dir && name.starts_with('.') {
            FILE_ATTRIBUTE_HIDDEN.0
        } else {
            0
        }
    });
    should_skip_walk_entry_with_excludes(name, attrs, is_dir, extra_excludes)
}

pub fn parse_notify_buffer(mut buf: &[u8]) -> Vec<(u32, String)> {
    const HEADER: usize = 12;
    let mut out = Vec::new();
    loop {
        let Some(header) = buf.get(..HEADER) else {
            return Vec::new();
        };
        let field = |i| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        let next = field(0) as usize;
        let action = field(4);
        let len = field(8) as usize;
        if len == 0 || !len.is_multiple_of(2) || len > buf.len() - HEADER {
            return Vec::new();
        }
        let end = HEADER + len;
        let units: Vec<_> = buf[HEADER..end]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        out.push((action, String::from_utf16_lossy(&units)));
        if next == 0 {
            return out;
        }
        if next < end || !next.is_multiple_of(4) || next > buf.len() - HEADER {
            return Vec::new();
        }
        buf = &buf[next..];
    }
}
