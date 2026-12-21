use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Memory::{GetProcessHeap, HEAP_FLAGS, HeapCompact};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Services::{
    ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_HANDLE,
    SC_MANAGER_ALL_ACCESS, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS,
    SERVICE_AUTO_START, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL,
    SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE,
    SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{PCWSTR, PWSTR};

use crate::indexer::arena::{FileArena, FileHit};
use crate::indexer::ntfs_usn::{scan_all_ntfs_volumes, spawn_usn_journal_watchers};

pub const NTFS_SERVICE_NAME: &str = "WincastNtfsIndex";
pub const NTFS_SERVICE_DISPLAY: &str = "Wincast Instant NTFS File Indexer";
pub const NTFS_PIPE_NAME: &str = r"\\.\pipe\WincastNtfsIndex";
const LEGACY_SERVICE_NAME: &str = "TinycastNtfsIndex";
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

const CMD_STATUS: u8 = 1;
const CMD_SEARCH: u8 = 2;
const CMD_REBUILD: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatusInfo {
    pub ready: bool,
    pub indexed_count: u64,
    pub volumes: Vec<char>,
}

struct ServiceShared {
    arena: Arc<RwLock<FileArena>>,
    volumes: RwLock<Vec<char>>,
    ready: AtomicBool,
    rebuild_requested: Arc<AtomicBool>,
    rebuild_in_progress: AtomicBool,
}

struct OwnedScHandle(SC_HANDLE);

impl OwnedScHandle {
    fn new(handle: SC_HANDLE) -> Self {
        Self(handle)
    }

    fn raw(&self) -> SC_HANDLE {
        self.0
    }
}

impl Drop for OwnedScHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: This guard exclusively owns the service handle.
            let _ = unsafe { CloseServiceHandle(self.0) };
        }
    }
}

struct OwnedLocal(HLOCAL);

impl Drop for OwnedLocal {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: This guard exclusively owns the LocalAlloc-allocated block.
            let _ = unsafe { LocalFree(Some(self.0)) };
        }
    }
}

static SVC_STOP_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static SVC_STOP_EVENT: OnceLock<isize> = OnceLock::new();
static SVC_STATUS_HANDLE: OnceLock<isize> = OnceLock::new();

pub fn query_service_status() -> Option<ServiceStatusInfo> {
    let resp = send_pipe_request(&[CMD_STATUS]).ok()?;
    decode_status_response(&resp)
}

pub fn query_service_search(query: &str, limit: usize) -> Option<Vec<FileHit>> {
    let req = encode_search_request(query, limit as u32);
    let resp = send_pipe_request(&req).ok()?;
    decode_search_response(&resp)
}

pub fn trigger_service_rebuild() -> bool {
    send_pipe_request(&[CMD_REBUILD])
        .ok()
        .is_some_and(|r| r.first().copied() == Some(1))
}

pub fn launch_elevated_service_action(install: bool) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    let flag = if install {
        "--install-ntfs-service"
    } else {
        "--uninstall-ntfs-service"
    };
    let verb = to_wide_null("runas");
    let file = to_wide_null(&exe.to_string_lossy());
    let params = to_wide_null(flag);
    // SAFETY: `verb`, `file`, and `params` are valid NUL-terminated UTF-16 strings.
    let inst = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    if (inst.0 as isize) <= 32 {
        bail!("UAC elevation was cancelled or failed");
    }
    Ok(())
}

pub fn installed_service_exe_path() -> PathBuf {
    let base = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    base.join("Wincast").join("wincast-ntfs-service.exe")
}

fn stop_service_and_wait(svc: SC_HANDLE) {
    let mut status = SERVICE_STATUS::default();
    let _ = unsafe { ControlService(svc, SERVICE_CONTROL_STOP, &mut status) };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if unsafe { QueryServiceStatus(svc, &mut status) }.is_ok()
            && status.dwCurrentState == SERVICE_STOPPED
        {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn install_and_start_service() -> Result<()> {
    let src_exe = std::env::current_exe().context("resolve executable path")?;
    let dest_exe = installed_service_exe_path();
    let scm = OwnedScHandle::new(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
            .context("OpenSCManagerW failed (run as Administrator)")?,
    );

    let legacy_name = to_wide_null(LEGACY_SERVICE_NAME);
    if let Ok(legacy) =
        unsafe { OpenServiceW(scm.raw(), PCWSTR(legacy_name.as_ptr()), SERVICE_ALL_ACCESS) }
    {
        let legacy = OwnedScHandle::new(legacy);
        stop_service_and_wait(legacy.raw());
        let _ = unsafe { DeleteService(legacy.raw()) };
    }

    let svc_name = to_wide_null(NTFS_SERVICE_NAME);
    let existing =
        unsafe { OpenServiceW(scm.raw(), PCWSTR(svc_name.as_ptr()), SERVICE_ALL_ACCESS) }
            .ok()
            .map(OwnedScHandle::new);
    if let Some(svc) = &existing {
        stop_service_and_wait(svc.raw());
    }

    if let Some(parent) = dest_exe.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    if src_exe != dest_exe {
        std::fs::copy(&src_exe, &dest_exe)
            .with_context(|| format!("copy {} to {}", src_exe.display(), dest_exe.display()))?;
    }

    let bin_w = to_wide_null(&format!("\"{}\" --ntfs-service", dest_exe.display()));
    let display = to_wide_null(NTFS_SERVICE_DISPLAY);
    let svc = match existing {
        Some(svc) => {
            unsafe {
                ChangeServiceConfigW(
                    svc.raw(),
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_w.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR(display.as_ptr()),
                )
            }
            .context("ChangeServiceConfigW failed")?;
            svc
        }
        None => OwnedScHandle::new(
            unsafe {
                CreateServiceW(
                    scm.raw(),
                    PCWSTR(svc_name.as_ptr()),
                    PCWSTR(display.as_ptr()),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_w.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
            }
            .context("CreateServiceW failed")?,
        ),
    };

    let _ = unsafe { StartServiceW(svc.raw(), None) };
    Ok(())
}

pub fn uninstall_service() -> Result<()> {
    let scm = OwnedScHandle::new(
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
            .context("OpenSCManagerW failed (run as Administrator)")?,
    );
    let svc_name = to_wide_null(NTFS_SERVICE_NAME);
    if let Ok(svc) =
        unsafe { OpenServiceW(scm.raw(), PCWSTR(svc_name.as_ptr()), SERVICE_ALL_ACCESS) }
    {
        let svc = OwnedScHandle::new(svc);
        stop_service_and_wait(svc.raw());
        let _ = unsafe { DeleteService(svc.raw()) };
    }
    let dest = installed_service_exe_path();
    let _ = std::fs::remove_file(&dest);
    if let Some(dir) = dest.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

pub fn run_windows_service_dispatcher() -> Result<()> {
    let mut name_buf = to_wide_null(NTFS_SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name_buf.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: `table` is properly null-terminated and `name_buf` outlives the call.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .context("StartServiceCtrlDispatcherW failed")?;
    Ok(())
}

pub fn run_foreground_ntfs_server() -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
    let res = run_ntfs_pipe_server(stop, stop_event);
    let _ = unsafe { CloseHandle(stop_event) };
    res
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let stop = Arc::new(AtomicBool::new(false));
    let _ = SVC_STOP_FLAG.set(Arc::clone(&stop));

    let Ok(stop_event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
        return;
    };
    let _ = SVC_STOP_EVENT.set(stop_event.0 as isize);

    let svc_name = to_wide_null(NTFS_SERVICE_NAME);
    let Ok(status_handle) = (unsafe {
        RegisterServiceCtrlHandlerExW(PCWSTR(svc_name.as_ptr()), Some(service_ctrl_handler), None)
    }) else {
        let _ = unsafe { CloseHandle(stop_event) };
        return;
    };
    let _ = SVC_STATUS_HANDLE.set(status_handle.0 as isize);

    report_service_state(status_handle, SERVICE_START_PENDING, 0, 3000);
    report_service_state(status_handle, SERVICE_RUNNING, 0, 0);

    let _ = run_ntfs_pipe_server(stop, stop_event);

    report_service_state(status_handle, SERVICE_STOPPED, 0, 0);
    let _ = unsafe { CloseHandle(stop_event) };
}

unsafe extern "system" fn service_ctrl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
        if let Some(h) = SVC_STATUS_HANDLE.get() {
            report_service_state(
                SERVICE_STATUS_HANDLE(*h as *mut c_void),
                SERVICE_STOP_PENDING,
                0,
                3000,
            );
        }
        if let Some(flag) = SVC_STOP_FLAG.get() {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(ev) = SVC_STOP_EVENT.get() {
            let _ = unsafe { SetEvent(HANDLE(*ev as *mut c_void)) };
        }
    }
    0
}

fn report_service_state(
    handle: SERVICE_STATUS_HANDLE,
    state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE,
    exit_code: u32,
    wait_hint: u32,
) {
    let accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint,
    };
    let _ = unsafe { SetServiceStatus(handle, &status) };
}

fn run_ntfs_pipe_server(stop: Arc<AtomicBool>, stop_event: HANDLE) -> Result<()> {
    let shared = Arc::new(ServiceShared {
        arena: Arc::new(RwLock::new(FileArena::new())),
        volumes: RwLock::new(Vec::new()),
        ready: AtomicBool::new(false),
        rebuild_requested: Arc::new(AtomicBool::new(false)),
        rebuild_in_progress: AtomicBool::new(false),
    });

    let indexer_shared = Arc::clone(&shared);
    let indexer_stop = Arc::clone(&stop);
    let indexer_thread = thread::spawn(move || {
        ntfs_indexer_lifecycle(indexer_shared, indexer_stop);
    });

    // SDDL: Authenticated Users get read/write pipe connect; LocalSystem & Admins get full control.
    let sddl = to_wide_null("D:(A;;GRGW;;;AU)(A;;GA;;;SY)(A;;GA;;;BA)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let sd_ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .is_ok();
    let _sd_guard = sd_ok.then(|| OwnedLocal(HLOCAL(sd.0)));

    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    let pipe_name = to_wide_null(NTFS_PIPE_NAME);
    let connect_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;

    let mut pipe = INVALID_HANDLE_VALUE;
    while !stop.load(Ordering::Relaxed) {
        if pipe == INVALID_HANDLE_VALUE {
            // SAFETY: Creates a persistent local-only duplex named pipe with explicit DACL when available.
            pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(pipe_name.as_ptr()),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    8,
                    64 * 1024,
                    64 * 1024,
                    500,
                    sd_ok.then_some(&sa as *const SECURITY_ATTRIBUTES),
                )
            };
            if pipe == INVALID_HANDLE_VALUE {
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        }

        let _ = unsafe { ResetEvent(connect_event) };
        let mut overlapped = OVERLAPPED {
            hEvent: connect_event,
            ..Default::default()
        };
        let connected = match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
            Ok(()) => true,
            Err(_) => match unsafe { GetLastError() } {
                ERROR_PIPE_CONNECTED => true,
                ERROR_IO_PENDING => {
                    let handles = [connect_event, stop_event];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        let mut transferred = 0u32;
                        unsafe { GetOverlappedResult(pipe, &overlapped, &mut transferred, false) }
                            .is_ok()
                    } else {
                        let _ = unsafe { CancelIoEx(pipe, Some(&overlapped)) };
                        let mut transferred = 0u32;
                        let _ = unsafe {
                            GetOverlappedResult(pipe, &overlapped, &mut transferred, true)
                        };
                        false
                    }
                }
                _ => {
                    let _ = unsafe { CloseHandle(pipe) };
                    pipe = INVALID_HANDLE_VALUE;
                    false
                }
            },
        };

        if connected && !stop.load(Ordering::Relaxed) {
            handle_pipe_client(pipe, connect_event, &shared);
            let _ = unsafe { FlushFileBuffers(pipe) };
            let _ = unsafe { DisconnectNamedPipe(pipe) };
        }
    }

    if pipe != INVALID_HANDLE_VALUE {
        let _ = unsafe { CloseHandle(pipe) };
    }
    let _ = unsafe { CloseHandle(connect_event) };
    let _ = indexer_thread.join();
    Ok(())
}

fn ntfs_indexer_lifecycle(shared: Arc<ServiceShared>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        shared.rebuild_in_progress.store(true, Ordering::SeqCst);
        shared.rebuild_requested.store(false, Ordering::SeqCst);
        // Release any previous arena before scanning so rebuild never doubles peak RAM.
        if let Ok(mut guard) = shared.arena.write() {
            *guard = FileArena::new();
        }
        let (arena, vols) = match scan_all_ntfs_volumes(&stop) {
            Ok(result) => result,
            Err(_) => {
                shared.rebuild_in_progress.store(false, Ordering::SeqCst);
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
        };
        let cursors = arena.cursors.clone();
        if let Ok(mut guard) = shared.arena.write() {
            *guard = arena;
        }
        if let Ok(mut vguard) = shared.volumes.write() {
            *vguard = vols;
        }
        shared.ready.store(true, Ordering::SeqCst);
        // SAFETY: Compacting our own process heap and trimming the working set releases
        // temporary scan pages back to Windows.
        unsafe {
            if let Ok(heap) = GetProcessHeap() {
                let _ = HeapCompact(heap, HEAP_FLAGS(0));
            }
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }

        let watch_stop = Arc::new(AtomicBool::new(false));
        let watchers = spawn_usn_journal_watchers(
            cursors,
            Arc::clone(&shared.arena),
            Arc::clone(&watch_stop),
            Arc::clone(&shared.rebuild_requested),
        );
        shared.rebuild_in_progress.store(false, Ordering::SeqCst);

        while !stop.load(Ordering::Relaxed) && !shared.rebuild_requested.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
        watch_stop.store(true, Ordering::SeqCst);
        for w in watchers {
            let _ = w.join();
        }
    }
}

fn handle_pipe_client(pipe: HANDLE, io_event: HANDLE, shared: &ServiceShared) {
    let Ok(req) = read_frame(pipe, Some(io_event)) else {
        return;
    };
    let Some(&cmd) = req.first() else {
        return;
    };
    let resp = match cmd {
        CMD_STATUS => {
            let count = shared
                .arena
                .read()
                .map(|a| a.alive_count() as u64)
                .unwrap_or(0);
            let vols = shared.volumes.read().map(|v| v.clone()).unwrap_or_default();
            encode_status_response(shared.ready.load(Ordering::Relaxed), count, &vols)
        }
        CMD_SEARCH => {
            let hits = if let Some((query, limit)) = decode_search_request(&req) {
                shared
                    .arena
                    .read()
                    .map(|a| a.search(&query, limit as usize, || false))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            encode_search_response(&hits)
        }
        CMD_REBUILD => {
            if !shared.rebuild_in_progress.load(Ordering::SeqCst) {
                shared.rebuild_requested.store(true, Ordering::SeqCst);
                if shared.rebuild_in_progress.load(Ordering::SeqCst) {
                    shared.rebuild_requested.store(false, Ordering::SeqCst);
                }
            }
            vec![1u8]
        }
        _ => vec![0u8],
    };
    let _ = write_frame(pipe, &resp, Some(io_event));
}

fn send_pipe_request(payload: &[u8]) -> Result<Vec<u8>> {
    send_pipe_request_to(NTFS_PIPE_NAME, payload)
}

fn send_pipe_request_to(pipe_name: &str, payload: &[u8]) -> Result<Vec<u8>> {
    let wide = to_wide_null(pipe_name);
    // Quick non-blocking wait check so missing service fails in <1ms.
    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 25) };
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .context("connect to Wincast NTFS pipe")?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!("invalid pipe handle"));
    }
    let result = (|| {
        write_frame(handle, payload, None)?;
        read_frame(handle, None)
    })();
    let _ = unsafe { CloseHandle(handle) };
    result
}

fn write_frame(handle: HANDLE, payload: &[u8], ov_event: Option<HANDLE>) -> Result<()> {
    let len = (payload.len() as u32).to_le_bytes();
    write_all_handle(handle, &len, ov_event)?;
    write_all_handle(handle, payload, ov_event)
}

fn read_frame(handle: HANDLE, ov_event: Option<HANDLE>) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    read_exact_handle(handle, &mut len_buf, ov_event)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        bail!("invalid IPC frame length {len}");
    }
    let mut buf = vec![0u8; len];
    read_exact_handle(handle, &mut buf, ov_event)?;
    Ok(buf)
}

fn write_all_handle(handle: HANDLE, mut data: &[u8], ov_event: Option<HANDLE>) -> Result<()> {
    while !data.is_empty() {
        let written = if let Some(ev) = ov_event {
            let _ = unsafe { ResetEvent(ev) };
            let mut ov = OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            };
            let res = unsafe { WriteFile(handle, Some(data), None, Some(&mut ov)) };
            if res.is_err() && unsafe { GetLastError() } != ERROR_IO_PENDING {
                res?;
            }
            let mut n = 0u32;
            unsafe { GetOverlappedResult(handle, &ov, &mut n, true) }?;
            n
        } else {
            let mut n = 0u32;
            unsafe { WriteFile(handle, Some(data), Some(&mut n), None) }?;
            n
        };
        if written == 0 {
            bail!("short write on named pipe");
        }
        data = &data[written as usize..];
    }
    Ok(())
}

fn read_exact_handle(handle: HANDLE, mut buf: &mut [u8], ov_event: Option<HANDLE>) -> Result<()> {
    while !buf.is_empty() {
        let read = if let Some(ev) = ov_event {
            let _ = unsafe { ResetEvent(ev) };
            let mut ov = OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            };
            let res = unsafe { ReadFile(handle, Some(buf), None, Some(&mut ov)) };
            if res.is_err() && unsafe { GetLastError() } != ERROR_IO_PENDING {
                res?;
            }
            let mut n = 0u32;
            unsafe { GetOverlappedResult(handle, &ov, &mut n, true) }?;
            n
        } else {
            let mut n = 0u32;
            unsafe { ReadFile(handle, Some(buf), Some(&mut n), None) }?;
            n
        };
        if read == 0 {
            bail!("unexpected EOF on named pipe");
        }
        buf = &mut buf[read as usize..];
    }
    Ok(())
}

pub fn encode_status_response(ready: bool, count: u64, volumes: &[char]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + volumes.len());
    out.push(1);
    out.push(u8::from(ready));
    out.extend_from_slice(&count.to_le_bytes());
    out.push(volumes.len().min(255) as u8);
    for &c in volumes.iter().take(255) {
        out.push(c as u8);
    }
    out
}

pub fn decode_status_response(buf: &[u8]) -> Option<ServiceStatusInfo> {
    if buf.len() < 11 || buf[0] != 1 {
        return None;
    }
    let ready = buf[1] != 0;
    let indexed_count = u64::from_le_bytes(buf[2..10].try_into().ok()?);
    let vol_len = buf[10] as usize;
    let vols = buf
        .get(11..11 + vol_len)?
        .iter()
        .map(|&b| b as char)
        .collect();
    Some(ServiceStatusInfo {
        ready,
        indexed_count,
        volumes: vols,
    })
}

pub fn encode_search_request(query: &str, limit: u32) -> Vec<u8> {
    let q = query.as_bytes();
    let mut out = Vec::with_capacity(9 + q.len());
    out.push(CMD_SEARCH);
    out.extend_from_slice(&limit.to_le_bytes());
    out.extend_from_slice(&(q.len() as u32).to_le_bytes());
    out.extend_from_slice(q);
    out
}

pub fn decode_search_request(buf: &[u8]) -> Option<(String, u32)> {
    if buf.len() < 9 || buf[0] != CMD_SEARCH {
        return None;
    }
    let limit = u32::from_le_bytes(buf[1..5].try_into().ok()?);
    let q_len = u32::from_le_bytes(buf[5..9].try_into().ok()?) as usize;
    let query = std::str::from_utf8(buf.get(9..9 + q_len)?)
        .ok()?
        .to_string();
    Some((query, limit.clamp(1, 200)))
}

pub fn encode_search_response(hits: &[FileHit]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + hits.len() * 64);
    out.push(1);
    out.extend_from_slice(&(hits.len() as u32).to_le_bytes());
    for h in hits {
        let nb = h.name.as_bytes();
        let pb = h.path.as_bytes();
        if nb.len() > u16::MAX as usize || pb.len() > u16::MAX as usize {
            continue;
        }
        out.push(u8::from(h.is_dir));
        out.extend_from_slice(&h.score.to_le_bytes());
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(nb);
        out.extend_from_slice(&(pb.len() as u16).to_le_bytes());
        out.extend_from_slice(pb);
    }
    out
}

pub fn decode_search_response(buf: &[u8]) -> Option<Vec<FileHit>> {
    if buf.len() < 5 || buf[0] != 1 {
        return None;
    }
    let count = u32::from_le_bytes(buf[1..5].try_into().ok()?) as usize;
    let mut off = 5usize;
    let mut out = Vec::with_capacity(count.min(200));
    for _ in 0..count {
        if off + 11 > buf.len() {
            break;
        }
        let is_dir = buf[off] != 0;
        let score = i64::from_le_bytes(buf[off + 1..off + 9].try_into().ok()?);
        let n_len = u16::from_le_bytes([buf[off + 9], buf[off + 10]]) as usize;
        off += 11;
        let name = std::str::from_utf8(buf.get(off..off + n_len)?)
            .ok()?
            .to_string();
        off += n_len;
        let p_len = u16::from_le_bytes([*buf.get(off)?, *buf.get(off + 1)?]) as usize;
        off += 2;
        let path = std::str::from_utf8(buf.get(off..off + p_len)?)
            .ok()?
            .to_string();
        off += p_len;
        out.push(FileHit {
            name,
            path,
            is_dir,
            score,
        });
    }
    Some(out)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Storage::FileSystem::FlushFileBuffers;

    #[test]
    fn roundtrips_ipc_status_and_search_frames() {
        let st_bytes = encode_status_response(true, 412_500, &['C', 'D']);
        let st = decode_status_response(&st_bytes).unwrap();
        assert_eq!(
            st,
            ServiceStatusInfo {
                ready: true,
                indexed_count: 412_500,
                volumes: vec!['C', 'D']
            }
        );

        let req = encode_search_request("ext:rs main", 50);
        assert_eq!(
            decode_search_request(&req),
            Some(("ext:rs main".into(), 50))
        );

        let hits = vec![
            FileHit {
                name: "main.rs".into(),
                path: r"D:\wincast\src\main.rs".into(),
                is_dir: false,
                score: 42_000,
            },
            FileHit {
                name: "src".into(),
                path: r"D:\wincast\src".into(),
                is_dir: true,
                score: 18_500,
            },
        ];
        let resp = encode_search_response(&hits);
        assert_eq!(decode_search_response(&resp), Some(hits));
    }

    #[test]
    fn overlapped_named_pipe_roundtrips_real_request_response() {
        let pipe_name = format!(r"\\.\pipe\WincastNtfsTest_{}", std::process::id());
        let mut arena = FileArena::new();
        let root = arena.add_root(r"D:\", 0, Some(5));
        arena.add_child(root, "needle.rs", false, 0, Some(6), false);

        let shared = Arc::new(ServiceShared {
            arena: Arc::new(RwLock::new(arena)),
            volumes: RwLock::new(vec!['D']),
            ready: AtomicBool::new(true),
            rebuild_requested: Arc::new(AtomicBool::new(false)),
            rebuild_in_progress: AtomicBool::new(false),
        });

        let srv_pipe_name = pipe_name.clone();
        let srv_shared = Arc::clone(&shared);
        let ready_sig = Arc::new(AtomicBool::new(false));
        let ready_c = Arc::clone(&ready_sig);

        let srv = thread::spawn(move || {
            let wide = to_wide_null(&srv_pipe_name);
            let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
            let pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    2,
                    16 * 1024,
                    16 * 1024,
                    500,
                    None,
                )
            };
            ready_c.store(true, Ordering::SeqCst);
            for _ in 0..2 {
                let _ = unsafe { ResetEvent(ev) };
                let mut ov = OVERLAPPED {
                    hEvent: ev,
                    ..Default::default()
                };
                if unsafe { ConnectNamedPipe(pipe, Some(&mut ov)) }.is_err()
                    && unsafe { GetLastError() } == ERROR_IO_PENDING
                {
                    let mut n = 0u32;
                    let _ = unsafe { GetOverlappedResult(pipe, &ov, &mut n, true) };
                }
                handle_pipe_client(pipe, ev, &srv_shared);
                let _ = unsafe { FlushFileBuffers(pipe) };
                let _ = unsafe { DisconnectNamedPipe(pipe) };
            }
            let _ = unsafe { CloseHandle(pipe) };
            let _ = unsafe { CloseHandle(ev) };
        });

        while !ready_sig.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
        let st_raw = send_pipe_request_to(&pipe_name, &[CMD_STATUS]).unwrap();
        let st = decode_status_response(&st_raw).unwrap();
        assert!(st.ready && st.indexed_count == 2 && st.volumes == vec!['D']);

        let sr_raw =
            send_pipe_request_to(&pipe_name, &encode_search_request("needle", 10)).unwrap();
        let hits = decode_search_response(&sr_raw).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, r"D:\needle.rs");

        srv.join().unwrap();
    }
}
