use super::{
    NTFS_SERVICE_NAME, install::installed_index_path, server::run_ntfs_pipe_server, to_wide_null,
};
use anyhow::{Context, Result};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::core::{PCWSTR, PWSTR};

static SVC_STOP_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static SVC_STOP_EVENT: OnceLock<isize> = OnceLock::new();
static SVC_STATUS_HANDLE: OnceLock<isize> = OnceLock::new();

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
    let res = run_ntfs_pipe_server(stop, stop_event, None);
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

    let _ = run_ntfs_pipe_server(stop, stop_event, Some(installed_index_path()));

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
