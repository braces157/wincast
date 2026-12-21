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
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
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

use crate::indexer::arena::{FileArena, FileHit, VolumeCursor};
use crate::indexer::ntfs_usn::{scan_all_ntfs_volumes, spawn_usn_journal_watchers};

pub const NTFS_SERVICE_NAME: &str = "WincastNtfsIndex";
pub const NTFS_SERVICE_DISPLAY: &str = "Wincast Instant NTFS File Indexer";
pub const NTFS_PIPE_NAME: &str = r"\\.\pipe\WincastNtfsIndex";
const LEGACY_SERVICE_NAME: &str = "TinycastNtfsIndex";
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

const MAX_RESULTS: u32 = 2048;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

const CMD_STATUS: u8 = 1;
const CMD_SEARCH: u8 = 2;
const CMD_REBUILD: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatusInfo {
    pub ready: bool,
    pub indexed_count: u64,
    pub volumes: Vec<char>,
}

#[derive(Default)]
enum ServicePhase {
    #[default]
    Scanning,
    Ready(Vec<char>),
    RebuildRequested,
    Failed,
}

#[derive(Default)]
struct ServiceShared {
    arena: Arc<RwLock<FileArena>>,
    phase: RwLock<ServicePhase>,
}

impl ServiceShared {
    fn request_rebuild(&self) {
        let mut phase = self.phase.write().unwrap_or_else(|e| e.into_inner());
        if matches!(*phase, ServicePhase::Ready(_) | ServicePhase::Failed) {
            *phase = ServicePhase::RebuildRequested;
        }
    }

    fn ready(&self) -> bool {
        self.phase
            .read()
            .is_ok_and(|p| matches!(*p, ServicePhase::Ready(_)))
    }

    fn status_response(&self) -> Vec<u8> {
        if let Ok(phase) = self.phase.read()
            && let ServicePhase::Ready(volumes) = &*phase
            && let Ok(arena) = self.arena.read()
        {
            return encode_status_response(true, arena.alive_count() as u64, volumes);
        }
        encode_status_response(false, 0, &[])
    }

    fn rescan(
        &self,
        scan: impl FnOnce() -> Result<(FileArena, Vec<char>)>,
    ) -> Result<Vec<VolumeCursor>> {
        *self.phase.write().unwrap_or_else(|e| e.into_inner()) = ServicePhase::Scanning;
        // Drop the previous arena before allocating a replacement.
        *self.arena.write().unwrap_or_else(|e| e.into_inner()) = FileArena::new();
        match scan() {
            Ok((arena, volumes)) => {
                let cursors = arena.cursors.clone();
                *self.arena.write().unwrap_or_else(|e| e.into_inner()) = arena;
                *self.phase.write().unwrap_or_else(|e| e.into_inner()) =
                    ServicePhase::Ready(volumes);
                Ok(cursors)
            }
            Err(err) => {
                *self.phase.write().unwrap_or_else(|e| e.into_inner()) = ServicePhase::Failed;
                Err(err)
            }
        }
    }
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
    let req = encode_search_request(query, limit.min(MAX_RESULTS as usize) as u32);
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
    let shared = Arc::new(ServiceShared::default());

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
            handle_pipe_client(pipe, connect_event, stop_event, &shared);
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
        let cursors = match shared.rescan(|| scan_all_ntfs_volumes(&stop)) {
            Ok(cursors) => cursors,
            Err(_) => {
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
        };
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
            {
                let shared = Arc::clone(&shared);
                Arc::new(move || shared.request_rebuild())
            },
        );
        while !stop.load(Ordering::Relaxed) && shared.ready() {
            thread::sleep(Duration::from_millis(200));
        }
        watch_stop.store(true, Ordering::SeqCst);
        for w in watchers {
            let _ = w.join();
        }
    }
}

fn handle_pipe_client(pipe: HANDLE, io_event: HANDLE, stop: HANDLE, shared: &ServiceShared) {
    let io = PipeIo::new(pipe, io_event, Some(stop));
    let Ok(req) = io.read_frame() else {
        return;
    };
    let Some(&cmd) = req.first() else {
        return;
    };
    let resp = match cmd {
        CMD_STATUS => shared.status_response(),
        CMD_SEARCH => {
            let Some((query, limit)) = decode_search_request(&req) else {
                return;
            };
            let Ok(phase) = shared.phase.read() else {
                return;
            };
            if !matches!(*phase, ServicePhase::Ready(_)) {
                // A client may still have cached a previously ready status.
                vec![0]
            } else {
                let Ok(arena) = shared.arena.read() else {
                    return;
                };
                let hits = arena.search(&query, limit as usize, || io.cancelled());
                encode_search_response(&hits)
            }
        }
        CMD_REBUILD => {
            shared.request_rebuild();
            vec![1u8]
        }
        _ => vec![0u8],
    };
    if io.write_frame(&resp).is_ok() {
        // One request per connection. Wait for the client to read and close before
        // disconnecting, without a synchronous flush that can block indefinitely.
        let _ = io.read_exact(&mut [0]);
    }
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
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .context("connect to Wincast NTFS pipe")?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!("invalid pipe handle"));
    }
    let result = (|| {
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
        let io = PipeIo::new(handle, event, None);
        let response = io.write_frame(payload).and_then(|()| io.read_frame());
        let _ = unsafe { CloseHandle(event) };
        response
    })();
    let _ = unsafe { CloseHandle(handle) };
    result
}

struct PipeIo {
    pipe: HANDLE,
    event: HANDLE,
    stop: Option<HANDLE>,
    deadline: Instant,
}

impl PipeIo {
    fn new(pipe: HANDLE, event: HANDLE, stop: Option<HANDLE>) -> Self {
        Self {
            pipe,
            event,
            stop,
            deadline: Instant::now() + IO_TIMEOUT,
        }
    }

    fn cancelled(&self) -> bool {
        Instant::now() >= self.deadline
            || self.stop.is_some_and(|stop| unsafe {
                WaitForMultipleObjects(&[stop], false, 0) == WAIT_OBJECT_0
            })
    }

    fn transfer(
        &self,
        issue: impl FnOnce(&mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> Result<usize> {
        if self.cancelled() {
            bail!("pipe I/O stopped or timed out");
        }
        unsafe { ResetEvent(self.event) }?;
        let mut ov = OVERLAPPED {
            hEvent: self.event,
            ..Default::default()
        };
        let mut n = 0;
        if let Err(err) = issue(&mut ov) {
            if err.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(err.into());
            }
            let handles = [self.event, self.stop.unwrap_or_default()];
            let count = if self.stop.is_some() { 2 } else { 1 };
            let timeout = self
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if unsafe { WaitForMultipleObjects(&handles[..count], false, timeout) } != WAIT_OBJECT_0
            {
                // The kernel may still reference ov and the borrowed buffer. Drain
                // the cancellation even when completion raced with CancelIoEx.
                unsafe {
                    let _ = CancelIoEx(self.pipe, Some(&ov));
                    let _ = GetOverlappedResult(self.pipe, &ov, &mut n, true);
                }
                bail!("pipe I/O stopped or timed out");
            }
        }
        unsafe { GetOverlappedResult(self.pipe, &ov, &mut n, false) }?;
        if n == 0 {
            bail!("unexpected EOF on named pipe");
        }
        Ok(n as usize)
    }

    fn write_frame(&self, payload: &[u8]) -> Result<()> {
        if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
            bail!("invalid IPC frame length {}", payload.len());
        }
        for mut data in [&(payload.len() as u32).to_le_bytes()[..], payload] {
            while !data.is_empty() {
                let written = self
                    .transfer(|ov| unsafe { WriteFile(self.pipe, Some(data), None, Some(ov)) })?;
                data = &data[written..];
            }
        }
        Ok(())
    }

    fn read_frame(&self) -> Result<Vec<u8>> {
        let mut header = [0; 4];
        self.read_exact(&mut header)?;
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > MAX_FRAME_BYTES {
            bail!("invalid IPC frame length {len}");
        }
        let mut buf = vec![0; len];
        self.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn read_exact(&self, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            let read =
                self.transfer(|ov| unsafe { ReadFile(self.pipe, Some(buf), None, Some(ov)) })?;
            buf = &mut buf[read..];
        }
        Ok(())
    }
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
    if query.len() > MAX_FRAME_BYTES - 9 {
        return Vec::new();
    }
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
    if buf.len() > MAX_FRAME_BYTES || q_len != buf.len() - 9 {
        return None;
    }
    let query = std::str::from_utf8(&buf[9..]).ok()?.to_string();
    Some((query, limit.clamp(1, MAX_RESULTS)))
}

pub fn encode_search_response(hits: &[FileHit]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + hits.len().min(MAX_RESULTS as usize) * 64);
    out.push(1);
    let mut encoded = 0u32;
    out.extend_from_slice(&encoded.to_le_bytes());
    for h in hits {
        let nb = h.name.as_bytes();
        let pb = h.path.as_bytes();
        if nb.len() > u16::MAX as usize || pb.len() > u16::MAX as usize {
            continue;
        }
        if encoded == MAX_RESULTS || out.len() + 13 + nb.len() + pb.len() > MAX_FRAME_BYTES {
            break;
        }
        encoded += 1;
        out.push(u8::from(h.is_dir));
        out.extend_from_slice(&h.score.to_le_bytes());
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(nb);
        out.extend_from_slice(&(pb.len() as u16).to_le_bytes());
        out.extend_from_slice(pb);
    }
    out[1..5].copy_from_slice(&encoded.to_le_bytes());
    out
}

pub fn decode_search_response(buf: &[u8]) -> Option<Vec<FileHit>> {
    if buf.len() < 5 || buf.len() > MAX_FRAME_BYTES || buf[0] != 1 {
        return None;
    }
    let count = u32::from_le_bytes(buf[1..5].try_into().ok()?) as usize;
    let mut off = 5usize;
    if count > MAX_RESULTS as usize || count > (buf.len() - 5) / 13 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if off + 11 > buf.len() {
            return None;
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
    (off == buf.len()).then_some(out)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let shared = Arc::new(ServiceShared::default());
        shared.rescan(|| Ok((arena, vec!['D']))).unwrap();

        let srv_pipe_name = pipe_name.clone();
        let srv_shared = Arc::clone(&shared);
        let ready_sig = Arc::new(AtomicBool::new(false));
        let ready_c = Arc::clone(&ready_sig);

        let srv = thread::spawn(move || {
            let wide = to_wide_null(&srv_pipe_name);
            let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
            let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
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
                handle_pipe_client(pipe, ev, stop, &srv_shared);
                let _ = unsafe { DisconnectNamedPipe(pipe) };
            }
            let _ = unsafe { CloseHandle(pipe) };
            let _ = unsafe { CloseHandle(ev) };
            let _ = unsafe { CloseHandle(stop) };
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

    #[test]
    fn codec_rejects_truncated_hit_count() {
        let hit = FileHit {
            name: "x".into(),
            path: r"C:\x".into(),
            is_dir: false,
            score: 9,
        };
        let mut invalid = hit.clone();
        invalid.name = "a".repeat(65536);
        let frame = encode_search_response(&[invalid, hit.clone()]);
        for n in 0..frame.len() {
            assert_eq!(decode_search_response(&frame[..n]), None);
        }
        assert_eq!(decode_search_response(&frame), Some(vec![hit.clone()]));
        let mut missing = frame;
        missing[1] = 2;
        assert_eq!(decode_search_response(&missing), None);
        assert_eq!(
            decode_search_request(&encode_search_request("x", 1500))
                .unwrap()
                .1,
            1500
        );
        let frame = encode_search_response(&vec![hit; 1500]);
        assert_eq!(decode_search_response(&frame).unwrap().len(), 1500);
        let long = FileHit {
            name: "x".into(),
            path: "x".repeat(65535),
            is_dir: false,
            score: 1,
        };
        let capped = encode_search_response(&vec![long; 70]);
        assert!(capped.len() <= MAX_FRAME_BYTES);
        assert_eq!(decode_search_response(&capped).unwrap().len(), 63);
        assert!(decode_search_response(&vec![1; MAX_FRAME_BYTES + 1]).is_none());
    }

    #[test]
    fn partial_frame_does_not_block_shutdown() {
        use std::io::Write;
        let name = format!(r"\\.\pipe\WincastPartial_{}", std::process::id());
        let wide = to_wide_null(&name);
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                500,
                None,
            )
        };
        assert_ne!(pipe, INVALID_HANDLE_VALUE);
        let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
        let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.unwrap();
        let mut client = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)
            .unwrap();
        client.write_all(&[8, 0, 0, 0, CMD_SEARCH]).unwrap();
        let signal = stop.0 as isize;
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            unsafe { SetEvent(HANDLE(signal as *mut c_void)) }.unwrap();
        });
        let start = Instant::now();
        let result = PipeIo::new(pipe, ev, Some(stop)).read_frame();
        assert!(result.unwrap_err().to_string().contains("stopped"));
        assert!(start.elapsed() < Duration::from_secs(2));
        stopper.join().unwrap();
        for h in [pipe, ev, stop] {
            unsafe { CloseHandle(h) }.unwrap();
        }
    }

    #[test]
    fn rebuild_failure_reports_unready() {
        let shared = ServiceShared::default();
        let status = || decode_status_response(&shared.status_response()).unwrap();
        shared.rescan(|| Ok((FileArena::new(), vec!['D']))).unwrap();
        assert!(status().ready);
        shared.request_rebuild();
        assert!(!status().ready);
        let result = shared.rescan(|| {
            assert!(!status().ready);
            bail!("scan failed")
        });
        assert!(result.is_err());
        assert_eq!(
            status(),
            ServiceStatusInfo {
                ready: false,
                indexed_count: 0,
                volumes: vec![]
            }
        );
        shared.rescan(|| Ok((FileArena::new(), vec!['C']))).unwrap();
        assert!(status().ready);
    }
}
