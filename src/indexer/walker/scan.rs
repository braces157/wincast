use super::{join_child_path, should_skip_walk_entry_with_excludes, to_wide_null};
use crate::indexer::arena::FileArena;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

const WORKER_THREADS: usize = 4;
const MAX_WALK_ENTRIES: usize = 750_000;
const MAX_PENDING_WALK_BATCHES: usize = 64;

struct WalkBatch {
    dir_path: String,
    volume_id: u8,
    entries: Vec<(String, bool)>,
}

struct WorkQueue {
    dirs: VecDeque<(String, u8)>,
    batches: Vec<WalkBatch>,
    active_workers: usize,
    done: bool,
}

pub fn walk_roots_parallel(
    roots: &[PathBuf],
    stop: &Arc<AtomicBool>,
    progress_count: &Arc<AtomicUsize>,
) -> FileArena {
    walk_roots_parallel_with_excludes(roots, &[], stop, progress_count)
}

pub fn walk_roots_parallel_with_excludes(
    roots: &[PathBuf],
    extra_excludes: &[String],
    stop: &Arc<AtomicBool>,
    progress_count: &Arc<AtomicUsize>,
) -> FileArena {
    let norm_excludes: Arc<Vec<String>> = Arc::new(
        extra_excludes
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
    );
    let mut arena = FileArena::with_capacity(64_000);
    let mut initial_dirs = VecDeque::new();

    for (vol_idx, root) in roots.iter().enumerate() {
        let vol_id = vol_idx.min(254) as u8;
        let root_str = root.to_string_lossy().into_owned();
        arena.add_root(&root_str, vol_id, None);
        initial_dirs.push_back((root_str, vol_id));
    }

    let queue = Arc::new((
        Mutex::new(WorkQueue {
            dirs: initial_dirs,
            batches: Vec::new(),
            active_workers: 0,
            done: false,
        }),
        Condvar::new(),
    ));
    let total_seen = Arc::new(AtomicUsize::new(0));
    progress_count.store(0, Ordering::Relaxed);

    let worker_count = WORKER_THREADS.min(roots.len().max(2)).min(4);
    let mut handles = Vec::with_capacity(worker_count);

    for _ in 0..worker_count {
        let q = Arc::clone(&queue);
        let stop_flag = Arc::clone(stop);
        let seen = Arc::clone(&total_seen);
        let prog = Arc::clone(progress_count);
        let ex = Arc::clone(&norm_excludes);
        handles.push(thread::spawn(move || {
            loop {
                if stop_flag.load(Ordering::Relaxed)
                    || seen.load(Ordering::Relaxed) >= MAX_WALK_ENTRIES
                {
                    break;
                }
                let next_dir = {
                    let (lock, cvar) = &*q;
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if stop_flag.load(Ordering::Relaxed) || st.done {
                            break None;
                        }
                        if let Some(item) = st.dirs.pop_front() {
                            st.active_workers += 1;
                            break Some(item);
                        }
                        if st.active_workers == 0 {
                            st.done = true;
                            cvar.notify_all();
                            break None;
                        }
                        st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                };

                let Some((dir_path, vol_id)) = next_dir else {
                    break;
                };

                let mut entries = Vec::new();
                let mut child_dirs = Vec::new();
                enumerate_dir_fast(&dir_path, &ex, &mut entries, &mut child_dirs);

                let added = entries.len();
                let (lock, cvar) = &*q;
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                while added > 0
                    && st.batches.len() >= MAX_PENDING_WALK_BATCHES
                    && !st.done
                    && !stop_flag.load(Ordering::Relaxed)
                {
                    st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                if added > 0 && !stop_flag.load(Ordering::Relaxed) {
                    let cur = seen.fetch_add(added, Ordering::Relaxed) + added;
                    prog.store(cur, Ordering::Relaxed);
                    st.batches.push(WalkBatch {
                        dir_path,
                        volume_id: vol_id,
                        entries,
                    });
                }
                if stop_flag.load(Ordering::Relaxed) {
                    st.done = true;
                } else if seen.load(Ordering::Relaxed) < MAX_WALK_ENTRIES {
                    for cd in child_dirs {
                        st.dirs.push_back((cd, vol_id));
                    }
                }
                st.active_workers = st.active_workers.saturating_sub(1);
                if (st.dirs.is_empty() || seen.load(Ordering::Relaxed) >= MAX_WALK_ENTRIES)
                    && st.active_workers == 0
                {
                    st.done = true;
                }
                cvar.notify_all();
            }

            let (lock, cvar) = &*q;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if stop_flag.load(Ordering::Relaxed)
                || (seen.load(Ordering::Relaxed) >= MAX_WALK_ENTRIES && st.active_workers == 0)
                || (st.dirs.is_empty() && st.active_workers == 0)
            {
                st.done = true;
            }
            cvar.notify_all();
        }));
    }

    loop {
        let (drained, done) = {
            let (lock, cvar) = &*queue;
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            while st.batches.is_empty() && !st.done && !stop.load(Ordering::Relaxed) {
                st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            let drained = std::mem::take(&mut st.batches);
            if !drained.is_empty() {
                cvar.notify_all();
            }
            let done = st.done && st.batches.is_empty();
            (drained, done)
        };
        for batch in drained {
            apply_walk_batch(&mut arena, batch);
        }
        if done || stop.load(Ordering::Relaxed) {
            break;
        }
    }

    if stop.load(Ordering::Relaxed) {
        let (lock, cvar) = &*queue;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.done = true;
        cvar.notify_all();
    }

    for h in handles {
        let _ = h.join();
    }

    progress_count.store(arena.alive_count(), Ordering::Relaxed);
    arena
}

fn apply_walk_batch(arena: &mut FileArena, batch: WalkBatch) {
    let Some(parent_idx) = arena.upsert_by_path(&batch.dir_path, true, batch.volume_id) else {
        return;
    };
    for (name, is_dir) in batch.entries {
        if is_dir {
            let full = join_child_path(&batch.dir_path, &name);
            let _ = arena.upsert_by_path(&full, true, batch.volume_id);
        } else {
            arena.add_child(parent_idx, &name, false, batch.volume_id, None, true);
        }
    }
}

fn enumerate_dir_fast(
    dir_path: &str,
    extra_excludes: &[String],
    entries: &mut Vec<(String, bool)>,
    child_dirs: &mut Vec<String>,
) {
    let pattern = if dir_path.ends_with('\\') {
        format!("{dir_path}*")
    } else {
        format!("{dir_path}\\*")
    };
    let wide_pattern = to_wide_null(&pattern);
    let mut data = WIN32_FIND_DATAW::default();

    // SAFETY: `wide_pattern` is NUL-terminated UTF-16 and `data` is valid writable storage.
    let handle = match unsafe {
        FindFirstFileExW(
            PCWSTR(wide_pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut WIN32_FIND_DATAW as *mut c_void,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    } {
        Ok(h) if h != INVALID_HANDLE_VALUE => h,
        _ => return,
    };

    loop {
        let name = wide_cstr_to_string(&data.cFileName);
        let attrs = data.dwFileAttributes;
        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        if !should_skip_walk_entry_with_excludes(&name, attrs, is_dir, extra_excludes) {
            if is_dir {
                let child = if dir_path.ends_with('\\') {
                    format!("{dir_path}{name}")
                } else {
                    format!("{dir_path}\\{name}")
                };
                child_dirs.push(child);
            }
            entries.push((name, is_dir));
        }
        // SAFETY: `handle` is an open search handle from `FindFirstFileExW`.
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            break;
        }
    }

    // SAFETY: `handle` is valid and owned by this function.
    let _ = unsafe { FindClose(handle) };
}

fn wide_cstr_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}
