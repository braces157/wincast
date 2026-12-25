use super::{apply_watch_events, parse_notify_buffer, to_wide_null};
use crate::indexer::arena::FileArena;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::thread::JoinHandle;
use std::time::Instant;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;

/// Room for changes that arrive while earlier ones are handled. Builds and installs make
/// thousands per second, and when they do not fit, the whole disk has to be walked again.
const WATCH_BUF_SIZE: usize = 256 * 1024;
/// The most that a network drive accepts.
const NETWORK_BUF_SIZE: usize = 64 * 1024;

pub struct LiveWatcherGroup {
    stop_event: isize,
    stop_flag: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    rescan_requested: Arc<AtomicBool>,
    last_activity: Arc<Mutex<Instant>>,
}

impl LiveWatcherGroup {
    pub fn start(roots: &[PathBuf], arena: Arc<RwLock<FileArena>>, dirty: Arc<AtomicBool>) -> Self {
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
        let rescan_requested = Arc::new(AtomicBool::new(false));
        let last_activity = Arc::new(Mutex::new(Instant::now()));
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
            let rescan_c = Arc::clone(&rescan_requested);
            let activity_c = Arc::clone(&last_activity);
            let h = thread::Builder::new()
                .name(format!("wincast-fs-watch-{vol_idx}"))
                .spawn(move || {
                    watch_root_loop(
                        &root_path, vol_id, &ex_c, arena_c, dirty_c, stop_c, stop_event, tx_c,
                        rescan_c, activity_c,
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

        Self {
            stop_event,
            stop_flag,
            threads,
            rescan_requested,
            last_activity,
        }
    }

    pub(crate) fn take_rescan_requested(&self) -> bool {
        self.rescan_requested.swap(false, Ordering::SeqCst)
    }

    pub(crate) fn last_activity(&self) -> Instant {
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn stop(self) {
        drop(self);
    }

    fn shutdown(&mut self) {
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
        self.shutdown();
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
    rescan_requested: Arc<AtomicBool>,
    last_activity: Arc<Mutex<Instant>>,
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
    let mut is_armed = false;
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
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
            if !is_armed && buf.len() > NETWORK_BUF_SIZE {
                buf = vec![0u8; NETWORK_BUF_SIZE];
                continue;
            }
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(());
            }
            break;
        }
        is_armed = true;
        // Signal readiness once the first overlapped ReadDirectoryChangesW is armed in the kernel.
        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(());
        }

        let wait_handles = [io_event, stop_handle];
        let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, INFINITE) };
        if wait == WAIT_OBJECT_0 {
            let mut bytes_transferred = 0u32;
            if unsafe {
                GetOverlappedResult(dir_handle, &overlapped, &mut bytes_transferred, false)
            }
            .is_ok()
            {
                if bytes_transferred == 0 {
                    if let Ok(_guard) = arena.write() {
                        if let Ok(mut activity) = last_activity.lock() {
                            *activity = Instant::now();
                        }
                        dirty.store(true, Ordering::Release);
                        rescan_requested.store(true, Ordering::Release);
                    }
                } else {
                    let events = buf
                        .get(..bytes_transferred as usize)
                        .map(parse_notify_buffer)
                        .unwrap_or_default();
                    if events.is_empty() {
                        rescan_requested.store(true, Ordering::Release);
                        continue;
                    }
                    apply_watch_events(
                        &root_str,
                        volume_id,
                        extra_excludes,
                        &events,
                        &arena,
                        &dirty,
                        &last_activity,
                    );
                }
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
