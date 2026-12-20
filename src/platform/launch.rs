use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::Threading::GetProcessId;
use windows::Win32::UI::Shell::{
    SEE_MASK_HMONITOR, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHELLEXECUTEINFOW_0,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SW_SHOWNORMAL, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR};

use crate::platform::window_mgr::{SnapOutcome, monitor_count, move_window_to_monitor};

const WATCH_POLL_BACKOFF: [Duration; 3] = [
    Duration::from_millis(40),
    Duration::from_millis(80),
    Duration::from_millis(150),
];
const WATCH_APPEAR_TIMEOUT: Duration = Duration::from_millis(3_500);
const WATCH_SETTLE_WINDOW: Duration = Duration::from_millis(600);
const WATCH_SETTLE_INTERVAL: Duration = Duration::from_millis(40);
const WATCH_SETTLE_STABLE: Duration = Duration::from_millis(300);
const MIN_APP_WINDOW_W: i32 = 120;
const MIN_APP_WINDOW_H: i32 = 80;

static LAUNCH_WATCH_GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
pub struct LaunchOptions<'a> {
    pub verb: &'a str,
    pub file: &'a str,
    pub args: Option<&'a str>,
    pub dir: Option<&'a str>,
    pub target_monitor: isize,
    pub follow_new_window: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowCandidate {
    hwnd: isize,
    pid: u32,
}

pub fn open_on_monitor(target: &str, target_monitor: isize) -> Result<()> {
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: target,
        args: None,
        dir: None,
        target_monitor,
        follow_new_window: true,
    })
}

pub fn shell_execute_on_monitor(opts: LaunchOptions<'_>) -> Result<()> {
    let should_watch = opts.follow_new_window && opts.target_monitor != 0 && monitor_count() > 1;
    let before_hwnds = if should_watch {
        snapshot_top_level_hwnds(std::process::id())
    } else {
        HashSet::new()
    };

    let verb_w = to_wide_null(opts.verb);
    let file_w = to_wide_null(opts.file);
    let args_w = opts.args.map(to_wide_null);
    let dir_w = opts.dir.map(to_wide_null);

    let mut mask = SEE_MASK_NOCLOSEPROCESS;
    if opts.target_monitor != 0 {
        mask |= SEE_MASK_HMONITOR;
    }

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mask,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: args_w.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null()),
        lpDirectory: dir_w.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null()),
        nShow: SW_SHOWNORMAL.0,
        Anonymous: if opts.target_monitor != 0 {
            SHELLEXECUTEINFOW_0 {
                hMonitor: HANDLE(opts.target_monitor as *mut c_void),
            }
        } else {
            SHELLEXECUTEINFOW_0::default()
        },
        ..Default::default()
    };

    // SAFETY: All wide string buffers (`verb_w`, `file_w`, `args_w`, `dir_w`) remain alive and
    // null-terminated for the entire duration of `ShellExecuteExW`, and `cbSize` matches
    // `SHELLEXECUTEINFOW`.
    let exec_res = unsafe { ShellExecuteExW(&mut sei) };

    let spawned_pid = if !sei.hProcess.is_invalid() {
        // SAFETY: `sei.hProcess` is a valid process handle returned by `ShellExecuteExW` because
        // `SEE_MASK_NOCLOSEPROCESS` was set; we query its PID and immediately close the handle.
        let pid = unsafe { GetProcessId(sei.hProcess) };
        let _ = unsafe { CloseHandle(sei.hProcess) };
        (pid != 0).then_some(pid)
    } else {
        None
    };

    if exec_res.is_err() {
        return Err(anyhow!("Failed to launch {}", opts.file));
    }

    if should_watch {
        watch_new_window_onto_monitor(opts.target_monitor, before_hwnds, spawned_pid);
    }
    Ok(())
}

/// Captures visible top-level app windows before an external shell call (such as
/// `SHOpenFolderAndSelectItems`) so newly opened windows can be routed onto `target_monitor`.
pub fn snapshot_before_external_launch(target_monitor: isize) -> Option<HashSet<isize>> {
    if target_monitor == 0 || monitor_count() <= 1 {
        return None;
    }
    Some(snapshot_top_level_hwnds(std::process::id()))
}

pub fn follow_external_launch_onto_monitor(
    target_monitor: isize,
    before_hwnds: Option<HashSet<isize>>,
) {
    if let Some(before) = before_hwnds
        && target_monitor != 0
    {
        watch_new_window_onto_monitor(target_monitor, before, None);
    }
}

fn watch_new_window_onto_monitor(
    target_monitor: isize,
    before_hwnds: HashSet<isize>,
    spawned_pid: Option<u32>,
) {
    let my_gen = LAUNCH_WATCH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let self_pid = std::process::id();

    let _ = std::thread::Builder::new()
        .name("wincast-launch-mon".into())
        .spawn(move || {
            let appear_deadline = Instant::now() + WATCH_APPEAR_TIMEOUT;
            let mut tracked: Option<isize> = None;
            let mut poll_step = 0usize;

            while Instant::now() < appear_deadline {
                if LAUNCH_WATCH_GEN.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                let candidates = collect_visible_app_windows(self_pid);
                // SAFETY: `GetForegroundWindow` takes no arguments and returns a handle or null.
                let fg = unsafe { GetForegroundWindow() }.0 as isize;
                if let Some(hwnd) =
                    pick_new_window_candidate(&candidates, &before_hwnds, spawned_pid, fg)
                {
                    tracked = Some(hwnd);
                    break;
                }
                let delay = WATCH_POLL_BACKOFF[poll_step.min(WATCH_POLL_BACKOFF.len() - 1)];
                poll_step = poll_step.saturating_add(1);
                std::thread::sleep(delay);
            }

            let Some(hwnd) = tracked else {
                return;
            };

            let mut moves = usize::from(ensure_window_on_monitor(hwnd, target_monitor));

            // Re-check briefly after window creation: apps like Electron/VS Code/browsers often
            // restore saved bounds onto another monitor 100–400ms after initially mapping.
            let settle_deadline = Instant::now() + WATCH_SETTLE_WINDOW;
            let mut stable_since: Option<Instant> = None;
            while Instant::now() < settle_deadline {
                if LAUNCH_WATCH_GEN.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                std::thread::sleep(WATCH_SETTLE_INTERVAL);
                // SAFETY: `IsWindow` safely validates any HWND value.
                if !unsafe { IsWindow(Some(HWND(hwnd as *mut c_void))).as_bool() } {
                    return;
                }
                if window_monitor(hwnd) == target_monitor {
                    let since = *stable_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= WATCH_SETTLE_STABLE {
                        return;
                    }
                } else {
                    stable_since = None;
                    if ensure_window_on_monitor(hwnd, target_monitor) {
                        moves += 1;
                        if moves >= 2 {
                            return;
                        }
                    }
                }
            }
        });
}

fn ensure_window_on_monitor(hwnd: isize, target_monitor: isize) -> bool {
    if window_monitor(hwnd) == target_monitor {
        return false;
    }
    let moved = matches!(
        move_window_to_monitor(hwnd, target_monitor),
        Ok(SnapOutcome::Snapped)
    );
    moved && window_monitor(hwnd) == target_monitor
}

fn window_monitor(hwnd: isize) -> isize {
    // SAFETY: `MonitorFromWindow` accepts any HWND and falls back safely to the nearest monitor.
    unsafe { MonitorFromWindow(HWND(hwnd as *mut c_void), MONITOR_DEFAULTTONEAREST) }.0 as isize
}

fn pick_new_window_candidate(
    current: &[WindowCandidate],
    before_hwnds: &HashSet<isize>,
    spawned_pid: Option<u32>,
    foreground_hwnd: isize,
) -> Option<isize> {
    let new_windows: Vec<WindowCandidate> =
        current.iter().copied().filter(|w| !before_hwnds.contains(&w.hwnd)).collect();
    if new_windows.is_empty() {
        return None;
    }
    if let Some(pid) = spawned_pid
        && let Some(hit) = new_windows.iter().find(|w| w.pid == pid)
    {
        return Some(hit.hwnd);
    }
    if foreground_hwnd != 0
        && let Some(hit) = new_windows.iter().find(|w| w.hwnd == foreground_hwnd)
    {
        return Some(hit.hwnd);
    }
    Some(new_windows[0].hwnd)
}

fn snapshot_top_level_hwnds(self_pid: u32) -> HashSet<isize> {
    struct Ctx {
        self_pid: u32,
        out: HashSet<isize>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live stack `Ctx` for the duration of `EnumWindows`.
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        let mut pid: u32 = 0;
        // SAFETY: `GetWindowThreadProcessId` accepts any HWND and writes only into `pid`.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != 0 && pid != ctx.self_pid {
            ctx.out.insert(hwnd.0 as isize);
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        self_pid,
        out: HashSet::new(),
    };
    // SAFETY: `enum_proc` only reads/mutates `ctx` while `EnumWindows` executes synchronously.
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut Ctx) as isize)) };
    ctx.out
}

fn collect_visible_app_windows(self_pid: u32) -> Vec<WindowCandidate> {
    struct Ctx {
        self_pid: u32,
        out: Vec<WindowCandidate>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live stack `Ctx` for the duration of `EnumWindows`.
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
        if let Some(cand) = inspect_app_window(hwnd, ctx.self_pid) {
            ctx.out.push(cand);
        }
        BOOL(1)
    }

    let mut ctx = Ctx { self_pid, out: Vec::new() };
    // SAFETY: `enum_proc` only reads/mutates `ctx` while `EnumWindows` executes synchronously.
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut Ctx) as isize)) };
    ctx.out
}

fn inspect_app_window(hwnd: HWND, self_pid: u32) -> Option<WindowCandidate> {
    // SAFETY: Win32 window inspection calls accept any HWND and write only into stack locals.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        if GetWindow(hwnd, GW_OWNER).ok().is_some_and(|owner| !owner.0.is_null()) {
            return None;
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 || (ex_style & WS_EX_NOACTIVATE.0) != 0 {
            return None;
        }

        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return None;
        }

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == self_pid {
            return None;
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        if (rect.right - rect.left) < MIN_APP_WINDOW_W
            || (rect.bottom - rect.top) < MIN_APP_WINDOW_H
        {
            return None;
        }

        let mut class_buf = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut class_buf);
        if len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
            if matches!(
                class_name.as_str(),
                "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "Progman"
                    | "WorkerW"
                    | "NotifyIconOverflowWindow"
                    | "Windows.UI.Core.CoreWindow"
            ) {
                return None;
            }
        }

        Some(WindowCandidate { hwnd: hwnd.0 as isize, pid })
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_spawned_pid_then_foreground_then_first_new_window() {
        let before: HashSet<isize> = [10, 20].into_iter().collect();
        let current = vec![
            WindowCandidate { hwnd: 10, pid: 100 },
            WindowCandidate { hwnd: 20, pid: 200 },
            WindowCandidate { hwnd: 30, pid: 300 },
            WindowCandidate { hwnd: 40, pid: 400 },
        ];

        // Prefers exact spawned PID match even if another new window is foreground
        assert_eq!(pick_new_window_candidate(&current, &before, Some(400), 30), Some(40));
        // Falls back to foreground new window when spawned PID is absent (broker/.lnk/UWP)
        assert_eq!(pick_new_window_candidate(&current, &before, None, 40), Some(40));
        assert_eq!(pick_new_window_candidate(&current, &before, Some(999), 40), Some(40));
        // Falls back to first newly created window if foreground is an existing window
        assert_eq!(pick_new_window_candidate(&current, &before, None, 10), Some(30));
        // Returns None if no new windows appeared
        assert_eq!(pick_new_window_candidate(&current[..2], &before, Some(100), 10), None);
    }
}
