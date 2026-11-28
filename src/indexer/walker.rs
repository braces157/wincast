use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};

use directories::UserDirs;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, GetDriveTypeW, GetLogicalDrives, OPEN_EXISTING,
    ReadDirectoryChangesW, WIN32_FIND_DATAW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;

use crate::indexer::arena::FileArena;

const DRIVE_FIXED: u32 = 3;
const WORKER_THREADS: usize = 4;
const MAX_WALK_ENTRIES: usize = 750_000;
const WATCH_BUF_SIZE: usize = 64 * 1024;

const SKIP_DIR_NAMES: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "windows",
    "programdata",
    "recovery",
    "perflogs",
    "msocache",
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    ".venv",
    "__pycache__",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".cache",
    ".cargo",
    ".rustup",
    "appdata",
    "winsxs",
    "installer",
];

pub fn discover_default_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    if let Some(user_dirs) = UserDirs::new() {
        let home = user_dirs.home_dir().to_path_buf();
        if home.exists() {
            seen.insert(home.to_string_lossy().to_lowercase());
            roots.push(home);
        }
    }

    let system_drive = std::env::var("SystemDrive")
        .ok()
        .and_then(|s| s.bytes().next())
        .map(|b| b.to_ascii_uppercase())
        .unwrap_or(b'C');

    let mask = unsafe { GetLogicalDrives() };
    for bit in 0..26u8 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = b'A' + bit;
        if letter == system_drive {
            continue;
        }
        let root_str = format!("{}:\\", letter as char);
        let wide = to_wide_null(&root_str);
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
        if drive_type == DRIVE_FIXED {
            let key = root_str.to_lowercase();
            if seen.insert(key) {
                roots.push(PathBuf::from(root_str));
            }
        }
    }

    if roots.is_empty() {
        roots.push(PathBuf::from(format!("{}:\\", system_drive as char)));
    }
    roots
}

pub fn should_skip_walk_entry(name: &str, attrs: u32, is_dir: bool) -> bool {
    should_skip_walk_entry_with_excludes(name, attrs, is_dir, &[])
}

pub fn should_skip_walk_entry_with_excludes(
    name: &str,
    attrs: u32,
    is_dir: bool,
    extra_excludes: &[String],
) -> bool {
    if name == "." || name == ".." || name.is_empty() {
        return true;
    }
    if (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0 {
        return true;
    }
    if is_dir && (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return true;
    }
    if is_dir {
        let lower = name.to_lowercase();
        if SKIP_DIR_NAMES.contains(&lower.as_str())
            || extra_excludes.iter().any(|ex| ex == &lower)
        {
            return true;
        }
        if lower.starts_with('.') && (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0 {
            return true;
        }
    }
    false
}

struct WalkBatch {
    dir_path: String,
    volume_id: u8,
    entries: Vec<(String, bool)>,
}

struct WorkQueue {
    dirs: VecDeque<(String, u8)>,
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
        let root_str = root.to_string_lossy().to_string();
        arena.add_root(&root_str, vol_id, None);
        initial_dirs.push_back((root_str, vol_id));
    }

    let queue = Arc::new((
        Mutex::new(WorkQueue { dirs: initial_dirs, active_workers: 0, done: false }),
        Condvar::new(),
    ));
    let batches: Arc<Mutex<Vec<WalkBatch>>> = Arc::new(Mutex::new(Vec::new()));
    let total_seen = Arc::new(AtomicUsize::new(0));
    progress_count.store(0, Ordering::Relaxed);

    let worker_count = WORKER_THREADS.min(roots.len().max(2)).min(4);
    let mut handles = Vec::with_capacity(worker_count);

    for _ in 0..worker_count {
        let q = Arc::clone(&queue);
        let b_out = Arc::clone(&batches);
        let stop_flag = Arc::clone(stop);
        let seen = Arc::clone(&total_seen);
        let prog = Arc::clone(progress_count);
        let ex = Arc::clone(&norm_excludes);
        handles.push(thread::spawn(move || {
            let mut local_batches = Vec::with_capacity(64);
            loop {
                if stop_flag.load(Ordering::Relaxed) || seen.load(Ordering::Relaxed) >= MAX_WALK_ENTRIES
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
                if added > 0 {
                    let cur = seen.fetch_add(added, Ordering::Relaxed) + added;
                    prog.store(cur, Ordering::Relaxed);
                    local_batches.push(WalkBatch { dir_path, volume_id: vol_id, entries });
                    if local_batches.len() >= 64 {
                        let mut guard = b_out.lock().unwrap_or_else(|e| e.into_inner());
                        guard.append(&mut local_batches);
                    }
                }

                let (lock, cvar) = &*q;
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                if seen.load(Ordering::Relaxed) < MAX_WALK_ENTRIES {
                    for cd in child_dirs {
                        st.dirs.push_back((cd, vol_id));
                    }
                }
                st.active_workers = st.active_workers.saturating_sub(1);
                if st.dirs.is_empty() && st.active_workers == 0 {
                    st.done = true;
                }
                cvar.notify_all();
            }

            if !local_batches.is_empty() {
                let mut guard = b_out.lock().unwrap_or_else(|e| e.into_inner());
                guard.append(&mut local_batches);
            }
        }));
    }

    for h in handles {
        let _ = h.join();
    }

    let mut collected = batches.lock().unwrap_or_else(|e| e.into_inner());
    collected.sort_by_key(|b| b.dir_path.len());
    for batch in collected.drain(..) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let parent_idx = match arena.upsert_by_path(&batch.dir_path, true, batch.volume_id) {
            Some(p) => p,
            None => continue,
        };
        for (name, is_dir) in batch.entries {
            arena.add_child(parent_idx, &name, is_dir, batch.volume_id, None, true);
        }
    }

    progress_count.store(arena.alive_count(), Ordering::Relaxed);
    arena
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

pub struct LiveWatcherGroup {
    stop_event: isize,
    stop_flag: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl LiveWatcherGroup {
    pub fn start(
        roots: &[PathBuf],
        arena: Arc<RwLock<FileArena>>,
        dirty: Arc<AtomicBool>,
    ) -> Self {
        Self::start_with_excludes(roots, &[], arena, dirty)
    }

    pub fn start_with_excludes(
        roots: &[PathBuf],
        extra_excludes: &[String],
        arena: Arc<RwLock<FileArena>>,
        dirty: Arc<AtomicBool>,
    ) -> Self {
        let norm_excludes: Arc<Vec<String>> = Arc::new(
            extra_excludes
                .iter()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
        );
        let stop_flag = Arc::new(AtomicBool::new(false));
        // SAFETY: Creates a manual-reset unnamed Win32 event object.
        let stop_handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .unwrap_or(HANDLE(std::ptr::null_mut()));
        let stop_event = stop_handle.0 as isize;
        let mut threads = Vec::new();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();

        for (vol_idx, root) in roots.iter().enumerate() {
            let root_path = root.clone();
            let vol_id = vol_idx.min(254) as u8;
            let arena_c = Arc::clone(&arena);
            let dirty_c = Arc::clone(&dirty);
            let stop_c = Arc::clone(&stop_flag);
            let ex_c = Arc::clone(&norm_excludes);
            let tx_c = ready_tx.clone();
            let h = thread::Builder::new()
                .name(format!("wincast-fs-watch-{vol_idx}"))
                .spawn(move || {
                    watch_root_loop(
                        &root_path,
                        vol_id,
                        &ex_c,
                        arena_c,
                        dirty_c,
                        stop_c,
                        stop_event,
                        tx_c,
                    );
                });
            if let Ok(handle) = h {
                threads.push(handle);
            }
        }
        drop(ready_tx);
        for _ in 0..threads.len() {
            let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
        }

        Self { stop_event, stop_flag, threads }
    }

    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if self.stop_event != 0 {
            // SAFETY: `stop_event` was created by `CreateEventW` and stays valid until after joins.
            let _ = unsafe { SetEvent(HANDLE(self.stop_event as *mut c_void)) };
        }
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
        if self.stop_event != 0 {
            // SAFETY: All watcher threads have exited; closing the handle is exclusive.
            let _ = unsafe { CloseHandle(HANDLE(self.stop_event as *mut c_void)) };
            self.stop_event = 0;
        }
    }
}

impl Drop for LiveWatcherGroup {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if self.stop_event != 0 {
            let _ = unsafe { SetEvent(HANDLE(self.stop_event as *mut c_void)) };
        }
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
        if self.stop_event != 0 {
            let _ = unsafe { CloseHandle(HANDLE(self.stop_event as *mut c_void)) };
            self.stop_event = 0;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn watch_root_loop(
    root: &Path,
    volume_id: u8,
    extra_excludes: &[String],
    arena: Arc<RwLock<FileArena>>,
    dirty: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    stop_event_raw: isize,
    ready_tx: std::sync::mpsc::Sender<()>,
) {
    let mut ready_tx = Some(ready_tx);
    let root_str = root.to_string_lossy().trim_end_matches('\\').to_string();
    let wide = to_wide_null(&root.to_string_lossy());
    // SAFETY: `wide` is NUL-terminated UTF-16; opens directory handle for overlapped change notifications.
    let dir_handle = match unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    } {
        Ok(h) if h != INVALID_HANDLE_VALUE => h,
        _ => {
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(());
            }
            return;
        }
    };

    // SAFETY: Creates a manual-reset event exclusively owned by this watcher thread.
    let Ok(io_event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
        let _ = unsafe { CloseHandle(dir_handle) };
        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(());
        }
        return;
    };

    let mut buf = vec![0u8; WATCH_BUF_SIZE];
    let mut overlapped = OVERLAPPED { hEvent: io_event, ..Default::default() };
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;
    let stop_handle = HANDLE(stop_event_raw as *mut c_void);

    while !stop_flag.load(Ordering::Relaxed) {
        let _ = unsafe { ResetEvent(io_event) };
        let issue = unsafe {
            ReadDirectoryChangesW(
                dir_handle,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                true,
                filter,
                None,
                Some(&mut overlapped),
                None,
            )
        };
        if let Err(_) = issue
            && unsafe { GetLastError() } != ERROR_IO_PENDING
        {
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(());
            }
            break;
        }
        // Signal readiness once the first overlapped ReadDirectoryChangesW is armed in the kernel.
        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(());
        }

        let wait_handles = [io_event, stop_handle];
        let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, INFINITE) };
        if wait == WAIT_OBJECT_0 {
            let mut bytes_transferred = 0u32;
            if unsafe { GetOverlappedResult(dir_handle, &overlapped, &mut bytes_transferred, false) }
                .is_ok()
                && bytes_transferred > 0
            {
                let events = parse_notify_buffer(&buf[..bytes_transferred as usize]);
                apply_watch_events(&root_str, volume_id, extra_excludes, &events, &arena, &dirty);
            }
        } else {
            // SAFETY: Cancel pending overlapped I/O and wait for completion before dropping `buf`.
            let _ = unsafe { CancelIoEx(dir_handle, Some(&overlapped)) };
            let mut transferred = 0u32;
            let _ = unsafe { GetOverlappedResult(dir_handle, &overlapped, &mut transferred, true) };
            break;
        }
    }

    let _ = unsafe { CloseHandle(io_event) };
    let _ = unsafe { CloseHandle(dir_handle) };
}

fn apply_watch_events(
    root_str: &str,
    volume_id: u8,
    extra_excludes: &[String],
    events: &[(u32, String)],
    arena: &Arc<RwLock<FileArena>>,
    dirty: &Arc<AtomicBool>,
) {
    if events.is_empty() {
        return;
    }
    let Ok(mut guard) = arena.write() else {
        return;
    };
    let mut pending_old: Option<String> = None;
    let mut changed = false;

    for (action, rel_path) in events {
        if path_has_skipped_segment(rel_path, extra_excludes) {
            continue;
        }
        let full = if root_str.ends_with('\\') {
            format!("{root_str}{rel_path}")
        } else {
            format!("{root_str}\\{rel_path}")
        };
        match *action {
            a if a == FILE_ACTION_ADDED.0 => {
                let is_dir = Path::new(&full).is_dir();
                if guard.upsert_by_path(&full, is_dir, volume_id).is_some() {
                    changed = true;
                }
            }
            a if a == FILE_ACTION_REMOVED.0 && guard.remove_by_path(&full) => {
                changed = true;
            }
            a if a == FILE_ACTION_RENAMED_OLD_NAME.0 => {
                pending_old = Some(full);
            }
            a if a == FILE_ACTION_RENAMED_NEW_NAME.0 => {
                let is_dir = Path::new(&full).is_dir();
                if let Some(old) = pending_old.take() {
                    guard.rename_by_path(&old, &full, is_dir, volume_id);
                } else {
                    let _ = guard.upsert_by_path(&full, is_dir, volume_id);
                }
                changed = true;
            }
            _ => {}
        }
    }
    if changed {
        dirty.store(true, Ordering::Relaxed);
    }
}

pub fn parse_notify_buffer(buf: &[u8]) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 12 <= buf.len() {
        let next_entry = u32::from_le_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        let action = u32::from_le_bytes([
            buf[offset + 4],
            buf[offset + 5],
            buf[offset + 6],
            buf[offset + 7],
        ]);
        let name_bytes = u32::from_le_bytes([
            buf[offset + 8],
            buf[offset + 9],
            buf[offset + 10],
            buf[offset + 11],
        ]) as usize;
        let name_start = offset + 12;
        let Some(name_end) = name_start.checked_add(name_bytes) else {
            break;
        };
        if name_end > buf.len() {
            break;
        }
        let units: Vec<u16> = buf[name_start..name_end]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        out.push((action, String::from_utf16_lossy(&units)));
        if next_entry == 0 {
            break;
        }
        offset = offset.saturating_add(next_entry);
    }
    out
}

fn path_has_skipped_segment(rel_path: &str, extra_excludes: &[String]) -> bool {
    rel_path.split('\\').any(|seg| {
        let lower = seg.to_lowercase();
        SKIP_DIR_NAMES.contains(&lower.as_str()) || extra_excludes.iter().any(|ex| ex == &lower)
    })
}

fn wide_cstr_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_notify_information_chain() {
        let mut buf = Vec::new();
        let name1: Vec<u16> = r"src\new.rs".encode_utf16().collect();
        let entry1_size = (12 + name1.len() * 2 + 3) & !3;
        buf.extend_from_slice(&(entry1_size as u32).to_le_bytes());
        buf.extend_from_slice(&FILE_ACTION_ADDED.0.to_le_bytes());
        buf.extend_from_slice(&((name1.len() * 2) as u32).to_le_bytes());
        for u in &name1 {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        buf.resize(entry1_size, 0);

        let name2: Vec<u16> = r"old.txt".encode_utf16().collect();
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&FILE_ACTION_REMOVED.0.to_le_bytes());
        buf.extend_from_slice(&((name2.len() * 2) as u32).to_le_bytes());
        for u in &name2 {
            buf.extend_from_slice(&u.to_le_bytes());
        }

        let events = parse_notify_buffer(&buf);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], (FILE_ACTION_ADDED.0, r"src\new.rs".to_string()));
        assert_eq!(events[1], (FILE_ACTION_REMOVED.0, "old.txt".to_string()));
    }

    #[test]
    fn walks_real_temp_directory_tree_fast() {
        let root = std::env::temp_dir().join(format!("wincast_walk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("alpha\\nested")).unwrap();
        std::fs::create_dir_all(root.join("node_modules\\pkg")).unwrap();
        std::fs::write(root.join("alpha\\nested\\demo.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("node_modules\\pkg\\skip.js"), "").unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let prog = Arc::new(AtomicUsize::new(0));
        let arena = walk_roots_parallel(std::slice::from_ref(&root), &stop, &prog);
        let _ = std::fs::remove_dir_all(&root);

        let hits = arena.search("demo.rs", 10, || false);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with(r"alpha\nested\demo.rs"));
        assert!(arena.search("skip.js", 10, || false).is_empty());
    }

    #[test]
    fn custom_extra_excludes_skip_matching_directories() {
        let root = std::env::temp_dir().join(format!("wincast_walk_ex_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("keep_dir")).unwrap();
        std::fs::create_dir_all(root.join("vendor_cache")).unwrap();
        std::fs::write(root.join("keep_dir\\ok.txt"), "ok").unwrap();
        std::fs::write(root.join("vendor_cache\\hidden.txt"), "skip").unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let prog = Arc::new(AtomicUsize::new(0));
        let excludes = vec!["Vendor_Cache".to_string()];
        let arena =
            walk_roots_parallel_with_excludes(std::slice::from_ref(&root), &excludes, &stop, &prog);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(arena.search("ok.txt", 10, || false).len(), 1);
        assert!(arena.search("hidden.txt", 10, || false).is_empty());
    }
}
