use std::collections::HashMap;
use std::mem::size_of;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME,
    GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, IsProcessCritical, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use crate::platform::launch::{LaunchOptions, shell_execute_on_monitor};

use super::identity::{ProcessInfo, is_critical_process};
use super::snapshot::set_instance_counts;

const MAX_PROCESS_IMAGE_PATH_CHARS: usize = 32_768;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminateOutcome {
    Terminated,
    AlreadyExited,
    PendingExit,
    IdentityMismatch,
    AccessDenied,
}

pub(super) fn current_pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

pub fn enumerate_running_processes() -> Vec<ProcessInfo> {
    let never_cancel = || false;
    try_enumerate_running_processes_with_cancel(&never_cancel).unwrap_or_default()
}

pub fn try_enumerate_running_processes() -> Result<Vec<ProcessInfo>> {
    let never_cancel = || false;
    try_enumerate_running_processes_with_cancel(&never_cancel)
}

pub(super) fn try_enumerate_running_processes_with_cancel<F>(
    is_cancelled: &F,
) -> Result<Vec<ProcessInfo>>
where
    F: Fn() -> bool,
{
    if is_cancelled() {
        return Ok(Vec::new());
    }
    let self_pid = current_pid();
    let window_titles = collect_visible_window_titles();
    if is_cancelled() {
        return Ok(Vec::new());
    }

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .context("CreateToolhelp32Snapshot failed")?;
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(anyhow!(
            "CreateToolhelp32Snapshot returned INVALID_HANDLE_VALUE"
        ));
    }

    let mut raw = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let iter_result: Result<()> = (|| {
        // SAFETY: `snapshot` is a valid ToolHelp handle checked against INVALID_HANDLE_VALUE,
        // and `entry.dwSize` is initialized before each call.
        unsafe {
            if let Err(err) = Process32FirstW(snapshot, &mut entry) {
                if GetLastError() == ERROR_NO_MORE_FILES {
                    return Ok(());
                }
                return Err(anyhow!("Process32FirstW failed: {err}"));
            }
            loop {
                if is_cancelled() {
                    break;
                }
                let pid = entry.th32ProcessID;
                let name = decode_wide_z(&entry.szExeFile);
                if pid != 0
                    && pid != 4
                    && pid != self_pid
                    && !name.is_empty()
                    && !is_critical_process(&name)
                {
                    let (exe_path, memory_bytes, creation_time) = query_process_details(pid);
                    if is_cancelled() {
                        break;
                    }
                    raw.push(ProcessInfo {
                        pid,
                        parent_pid: entry.th32ParentProcessID,
                        name,
                        exe_path,
                        creation_time,
                        memory_bytes,
                        threads: entry.cntThreads,
                        instance_count: 1,
                        window_title: window_titles.get(&pid).map(|titles| titles.join(" · ")),
                    });
                }
                entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
                if let Err(err) = Process32NextW(snapshot, &mut entry) {
                    if GetLastError() == ERROR_NO_MORE_FILES {
                        break;
                    }
                    return Err(anyhow!("Process32NextW failed: {err}"));
                }
            }
        }
        Ok(())
    })();

    // SAFETY: `snapshot` was verified valid above and is closed exactly once.
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    iter_result?;
    if is_cancelled() {
        return Ok(Vec::new());
    }

    set_instance_counts(&mut raw);

    raw.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.pid.cmp(&b.pid))
    });
    Ok(raw)
}

fn query_process_details(pid: u32) -> (Option<String>, u64, Option<u64>) {
    let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return (None, 0, None),
    };
    let exe_path = query_image_from_handle(handle);
    let mem_bytes = query_working_set_from_handle(handle);
    let creation_time = query_creation_time_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    (exe_path, mem_bytes, creation_time)
}

pub(super) fn query_process_image(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let path = query_image_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    path
}

fn query_image_from_handle(handle: HANDLE) -> Option<String> {
    let mut capacity = 512usize;
    loop {
        let mut buf = vec![0u16; capacity];
        let mut len = capacity as u32;
        // SAFETY: `handle` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION;
        // `buf` is valid for `len` UTF-16 code units and `len` receives the written length.
        let res = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        match res {
            Ok(()) if len > 0 => {
                return Some(String::from_utf16_lossy(
                    &buf[..(len as usize).min(capacity)],
                ));
            }
            Ok(()) => return None,
            Err(err)
                if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult()
                    && capacity < MAX_PROCESS_IMAGE_PATH_CHARS =>
            {
                let requested = len as usize;
                let next = capacity
                    .saturating_mul(2)
                    .max(requested)
                    .min(MAX_PROCESS_IMAGE_PATH_CHARS);
                if next <= capacity {
                    return None;
                }
                capacity = next;
            }
            Err(_) => return None,
        }
    }
}

fn query_working_set_from_handle(handle: HANDLE) -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: `pmc.cb` matches `size_of::<PROCESS_MEMORY_COUNTERS>()` and `handle` is valid.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            handle,
            &mut pmc,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok.as_bool() {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

fn query_creation_time_from_handle(handle: HANDLE) -> Option<u64> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `handle` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION and all
    // four `FILETIME` out-pointers point to initialized stack storage.
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok.is_ok() {
        let raw = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
        (raw != 0).then_some(raw)
    } else {
        None
    }
}

pub(super) fn terminate_pid(
    pid: u32,
    expected_creation_time: Option<u64>,
    wait_ms: u32,
) -> TerminateOutcome {
    let Some(expected_ct) = expected_creation_time else {
        return TerminateOutcome::IdentityMismatch;
    };
    let mut can_sync = true;
    let handle = match unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            can_sync = false;
            match unsafe {
                OpenProcess(
                    PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    pid,
                )
            } {
                Ok(h) => h,
                Err(err) => {
                    if err.code() == ERROR_INVALID_PARAMETER.to_hresult() {
                        return TerminateOutcome::AlreadyExited;
                    }
                    return TerminateOutcome::AccessDenied;
                }
            }
        }
    };

    // Validate the exact process instance on the SAME handle we are about to terminate.
    if query_creation_time_from_handle(handle) != Some(expected_ct) {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return TerminateOutcome::IdentityMismatch;
    }

    let mut is_critical = BOOL(0);
    let critical_check = unsafe { IsProcessCritical(handle, &mut is_critical as *mut BOOL) };
    if critical_check.is_err() || is_critical.as_bool() {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return TerminateOutcome::AccessDenied;
    }

    let term_res = unsafe { TerminateProcess(handle, 1) };
    let outcome = match term_res {
        Ok(()) => {
            if can_sync && wait_ms > 0 {
                // SAFETY: `handle` was opened with PROCESS_SYNCHRONIZE.
                if unsafe { WaitForSingleObject(handle, wait_ms) == WAIT_OBJECT_0 } {
                    TerminateOutcome::Terminated
                } else {
                    TerminateOutcome::PendingExit
                }
            } else {
                TerminateOutcome::PendingExit
            }
        }
        Err(_) => {
            // On Windows, TerminateProcess returns ERROR_ACCESS_DENIED when the target process
            // is already terminating (e.g. child exiting after its parent was killed).
            let exited = can_sync && unsafe { WaitForSingleObject(handle, 50) == WAIT_OBJECT_0 };
            if exited {
                TerminateOutcome::AlreadyExited
            } else {
                TerminateOutcome::AccessDenied
            }
        }
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    outcome
}

fn collect_visible_window_titles() -> HashMap<u32, Vec<String>> {
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `EnumWindows` invokes `enum_cb` synchronously on the calling thread with
        // `lparam` pointing to the live stack-allocated `HashMap<u32, Vec<String>>` below.
        unsafe {
            let map = &mut *(lparam.0 as *mut HashMap<u32, Vec<String>>);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            let mut cloaked: u32 = 0;
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut _,
                size_of::<u32>() as u32,
            );
            if cloaked != 0 {
                return BOOL(1);
            }
            let mut title_buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, &mut title_buf);
            if len <= 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&title_buf[..len as usize])
                .trim()
                .to_string();
            if title.is_empty() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                map.entry(pid).or_default().push(title);
            }
            BOOL(1)
        }
    }

    let mut map: HashMap<u32, Vec<String>> = HashMap::new();
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut map as *mut _ as isize));
    }
    map
}

fn decode_wide_z(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub(super) fn reveal_in_explorer(path: &Path, target_monitor: isize) -> Result<()> {
    let arg = format!("/select,\"{}\"", path.display());
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: "explorer.exe",
        args: Some(&arg),
        dir: None,
        target_monitor,
        follow_new_window: true,
    })
    .with_context(|| path.display().to_string())
}
