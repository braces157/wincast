use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize, IDispatch, IPersistFile, IServiceProvider, STGM_READ,
};
use windows::Win32::System::Threading::{
    GetProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellLinkW, IShellView, IShellWindows,
    SEE_MASK_HMONITOR, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHELLEXECUTEINFOW_0,
    SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellExecuteExW,
    ShellLink, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW,
    GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SHOW_WINDOW_CMD, SW_HIDE, SW_SHOWNORMAL,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, BSTR, Interface, PCWSTR, PWSTR};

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowCandidate {
    hwnd: isize,
    pid: u32,
    exe_lower: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LaunchIdentity {
    spawned_pid: Option<u32>,
    expected_exe_lower: Option<String>,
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
    if is_missing_local_path(opts.file) {
        return Err(anyhow!("Failed to launch {}", opts.file));
    }

    let should_watch = opts.follow_new_window && opts.target_monitor != 0 && monitor_count() > 1;
    let before_hwnds = if should_watch {
        snapshot_top_level_hwnds(std::process::id())
    } else {
        HashSet::new()
    };
    let expected_exe_lower = should_watch
        .then(|| resolve_expected_exe_lower(opts.file))
        .flatten();

    // Delegate through Explorer's shell desktop COM object so launched apps are parented to
    // `explorer.exe` instead of `wincast.exe` (preventing Task Manager from rolling windowless
    // descendants like game clients/crash handlers into Wincast's process group and memory total).
    // Only fall back to `ShellExecuteExW` when Explorer's desktop shell COM broker is unavailable;
    // never replay an explicit `IShellDispatch2::ShellExecute` dispatch failure (e.g. cancelled UAC).
    let spawned_pid = match try_shell_execute_via_explorer(opts, SW_SHOWNORMAL) {
        ExplorerLaunchOutcome::Dispatched => None,
        ExplorerLaunchOutcome::Unavailable => shell_execute_direct(opts)?,
        ExplorerLaunchOutcome::DispatchFailed(err) => {
            return Err(anyhow!("Failed to launch {}: {err}", opts.file));
        }
    };

    if should_watch {
        watch_new_window_onto_monitor(
            opts.target_monitor,
            before_hwnds,
            LaunchIdentity {
                spawned_pid,
                expected_exe_lower,
            },
        );
    }
    Ok(())
}

/// Returns the first path matching `exe` (e.g. `"wt.exe"`) found in `PATH`.
pub fn find_executable_on_path(exe: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(exe))
        .find(|candidate| candidate.is_file())
}

enum ExplorerLaunchOutcome {
    Dispatched,
    Unavailable,
    DispatchFailed(windows::core::Error),
}

pub(super) struct ComApartmentGuard {
    needs_uninit: bool,
    // COM initialization and teardown must stay on the same thread.
    _thread_bound: std::marker::PhantomData<*mut ()>,
}

impl ComApartmentGuard {
    pub(super) fn init_sta() -> windows::core::Result<Self> {
        // S_OK and S_FALSE both increment the COM init count. A different
        // apartment is usable but belongs to the caller and must not be released.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr != RPC_E_CHANGED_MODE {
            hr.ok()?;
        }
        Ok(Self {
            needs_uninit: hr.is_ok(),
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.needs_uninit {
            // SAFETY: Paired 1-to-1 with a successful `CoInitializeEx` on this thread, and
            // declared before all COM interfaces so it drops last.
            unsafe { CoUninitialize() };
        }
    }
}

fn acquire_explorer_shell_dispatch() -> windows::core::Result<(IShellDispatch2, Option<u32>)> {
    // SAFETY: All COM interfaces are queried via standard out-of-proc Shell automation on the
    // desktop window owned by `explorer.exe`.
    unsafe {
        let shell_windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let empty = VARIANT::default();
        let mut desktop_hwnd: i32 = 0;
        let desktop_disp: IDispatch = shell_windows.FindWindowSW(
            &empty,
            &empty,
            SWC_DESKTOP,
            &mut desktop_hwnd,
            SWFO_NEEDDISPATCH,
        )?;
        let explorer_pid =
            window_pid(desktop_hwnd as isize).or_else(|| window_pid(GetShellWindow().0 as isize));
        let service_provider: IServiceProvider = desktop_disp.cast()?;
        let shell_browser: IShellBrowser = service_provider.QueryService(&SID_STopLevelBrowser)?;
        let shell_view: IShellView = shell_browser.QueryActiveShellView()?;
        let bg_disp: IDispatch = shell_view.GetItemObject(SVGIO_BACKGROUND)?;
        let folder_view: IShellFolderViewDual = bg_disp.cast()?;
        let app_disp: IDispatch = folder_view.Application()?;
        let shell_dispatch: IShellDispatch2 = app_disp.cast()?;
        Ok((shell_dispatch, explorer_pid))
    }
}

fn try_shell_execute_via_explorer(
    opts: LaunchOptions<'_>,
    show_cmd: SHOW_WINDOW_CMD,
) -> ExplorerLaunchOutcome {
    let Ok(_com) = ComApartmentGuard::init_sta() else {
        return ExplorerLaunchOutcome::Unavailable;
    };

    let Ok((shell_dispatch, explorer_pid)) = acquire_explorer_shell_dispatch() else {
        return ExplorerLaunchOutcome::Unavailable;
    };

    // SAFETY: `shell_dispatch` is a valid COM proxy dropped before `_com` uninitializes COM.
    unsafe {
        if show_cmd != SW_HIDE
            && let Some(explorer_pid) = explorer_pid
        {
            // Scope foreground activation rights to the Explorer broker process rather than
            // `ASFW_ANY`; Windows propagates activation eligibility to the child Explorer spawns.
            let _ = AllowSetForegroundWindow(explorer_pid);
        }

        let file_bstr = BSTR::from(opts.file);
        let v_args = opts.args.map(VARIANT::from).unwrap_or_default();
        let v_dir = opts.dir.map(VARIANT::from).unwrap_or_default();
        let v_verb = if opts.verb.is_empty() {
            VARIANT::default()
        } else {
            VARIANT::from(opts.verb)
        };
        let v_show = VARIANT::from(show_cmd.0);

        match shell_dispatch.ShellExecute(&file_bstr, &v_args, &v_dir, &v_verb, &v_show) {
            Ok(()) => ExplorerLaunchOutcome::Dispatched,
            Err(err) => ExplorerLaunchOutcome::DispatchFailed(err),
        }
    }
}

fn shell_execute_direct(opts: LaunchOptions<'_>) -> Result<Option<u32>> {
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
        lpParameters: args_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null()),
        lpDirectory: dir_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null()),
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
    Ok(spawned_pid)
}

fn has_uri_scheme(target: &str) -> bool {
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    // Require >= 2 chars so Windows drive prefixes like `C:\...` are not mistaken for URI schemes.
    scheme.len() >= 2
        && first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_missing_local_path(target: &str) -> bool {
    if target.is_empty() || has_uri_scheme(target) {
        return false;
    }
    let looks_like_path = target.contains('\\') || target.contains('/');
    looks_like_path && !Path::new(target).exists()
}

fn resolve_expected_exe_lower(target: &str) -> Option<String> {
    if target.is_empty() || has_uri_scheme(target) {
        return None;
    }
    let path = Path::new(target);
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("exe") {
        return exe_file_name_lower(path);
    }
    if ext.eq_ignore_ascii_case("lnk") {
        return resolve_lnk_target_exe_lower(target);
    }
    None
}

fn exe_file_name_lower(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("exe") {
        return None;
    }
    let name = path.file_name()?.to_str()?.trim();
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

fn resolve_lnk_target_exe_lower(lnk_path: &str) -> Option<String> {
    let _com = ComApartmentGuard::init_sta().ok()?;
    let wide_path = to_wide_null(lnk_path);
    // SAFETY: `ShellLink` and `IPersistFile` are standard Shell COM interfaces dropped before
    // `_com` uninitializes COM; `wide_path` stays live for `Load`, and `buf` is a fixed stack array.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(PCWSTR(wide_path.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let resolved = String::from_utf16_lossy(&buf[..nul]);
        exe_file_name_lower(Path::new(resolved.trim()))
    }
}

fn process_exe_name_lower(pid: u32) -> Option<String> {
    // SAFETY: `OpenProcess` handle is closed before return and `QueryFullProcessImageNameW` writes
    // at most `len` UTF-16 code units into `buf`.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        exe_file_name_lower(Path::new(&full))
    }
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
        watch_new_window_onto_monitor(target_monitor, before, LaunchIdentity::default());
    }
}

fn watch_new_window_onto_monitor(
    target_monitor: isize,
    before_hwnds: HashSet<isize>,
    identity: LaunchIdentity,
) {
    let my_gen = LAUNCH_WATCH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let self_pid = std::process::id();
    let resolve_exe_names = identity.expected_exe_lower.is_some();

    let _ = std::thread::Builder::new()
        .name("wincast-launch-mon".into())
        .spawn(move || {
            let appear_deadline = Instant::now() + WATCH_APPEAR_TIMEOUT;
            let mut tracked = None;
            let mut poll_step = 0usize;

            while Instant::now() < appear_deadline {
                if LAUNCH_WATCH_GEN.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                let candidates =
                    collect_visible_app_windows(self_pid, &before_hwnds, resolve_exe_names);
                // SAFETY: `GetForegroundWindow` takes no arguments and returns a handle or null.
                let fg = unsafe { GetForegroundWindow() }.0 as isize;
                if let Some(candidate) =
                    pick_new_window_candidate(&candidates, &before_hwnds, &identity, fg)
                {
                    tracked = Some((candidate.hwnd, candidate.pid));
                    break;
                }
                let delay = WATCH_POLL_BACKOFF[poll_step.min(WATCH_POLL_BACKOFF.len() - 1)];
                poll_step = poll_step.saturating_add(1);
                std::thread::sleep(delay);
            }

            let Some((hwnd, pid)) = tracked else {
                return;
            };

            if LAUNCH_WATCH_GEN.load(Ordering::SeqCst) != my_gen || window_pid(hwnd) != Some(pid) {
                return;
            }
            let mut moves = usize::from(ensure_window_on_monitor(hwnd, target_monitor));

            // Re-check briefly after window creation: apps like Electron/VS Code/browsers often
            // restore saved bounds onto another monitor 100–400ms after initially mapping.
            let settle_deadline = Instant::now() + WATCH_SETTLE_WINDOW;
            let mut stable_since: Option<Instant> = None;
            while Instant::now() < settle_deadline {
                std::thread::sleep(WATCH_SETTLE_INTERVAL);
                // A closed window's handle can be reused by another process while we sleep.
                if LAUNCH_WATCH_GEN.load(Ordering::SeqCst) != my_gen
                    || window_pid(hwnd) != Some(pid)
                {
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

fn window_pid(hwnd: isize) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: The call writes to a live local and returns zero for an invalid handle.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn pick_new_window_candidate<'a>(
    current: &'a [WindowCandidate],
    before_hwnds: &HashSet<isize>,
    identity: &LaunchIdentity,
    foreground_hwnd: isize,
) -> Option<&'a WindowCandidate> {
    // A broker or launcher stub may hand off to a different foreground process.
    // With a known identity, keep waiting rather than moving an unrelated background app.
    let anonymous = identity.spawned_pid.is_none() && identity.expected_exe_lower.is_none();
    current
        .iter()
        .filter(|w| !before_hwnds.contains(&w.hwnd))
        .filter_map(|w| {
            let foreground = foreground_hwnd != 0 && w.hwnd == foreground_hwnd;
            let rank = if Some(w.pid) == identity.spawned_pid {
                0
            } else if w.exe_lower.is_some() && w.exe_lower == identity.expected_exe_lower {
                1
            } else if foreground || anonymous {
                2
            } else {
                return None;
            };
            Some(((rank, !foreground), w))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, w)| w)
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

fn collect_visible_app_windows(
    self_pid: u32,
    before_hwnds: &HashSet<isize>,
    resolve_exe_names: bool,
) -> Vec<WindowCandidate> {
    struct Ctx<'a> {
        self_pid: u32,
        before_hwnds: &'a HashSet<isize>,
        resolve_exe_names: bool,
        out: Vec<WindowCandidate>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live stack `Ctx` for the duration of `EnumWindows`.
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx<'_>) };
        if let Some(mut cand) = inspect_app_window(hwnd, ctx.self_pid) {
            if ctx.resolve_exe_names && !ctx.before_hwnds.contains(&cand.hwnd) {
                cand.exe_lower = process_exe_name_lower(cand.pid);
            }
            ctx.out.push(cand);
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        self_pid,
        before_hwnds,
        resolve_exe_names,
        out: Vec::new(),
    };
    // SAFETY: `enum_proc` only reads/mutates `ctx` while `EnumWindows` executes synchronously.
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut Ctx<'_>) as isize)) };
    ctx.out
}

fn inspect_app_window(hwnd: HWND, self_pid: u32) -> Option<WindowCandidate> {
    // SAFETY: Win32 window inspection calls accept any HWND and write only into stack locals.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        if GetWindow(hwnd, GW_OWNER)
            .ok()
            .is_some_and(|owner| !owner.0.is_null())
        {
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

        Some(WindowCandidate {
            hwnd: hwnd.0 as isize,
            pid,
            exe_lower: None,
        })
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_system32_exe(name: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot")
            .or_else(|| std::env::var_os("WINDIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        root.join("System32").join(name)
    }

    fn pick_hwnd(
        windows: &[WindowCandidate],
        before: &HashSet<isize>,
        identity: &LaunchIdentity,
        foreground: isize,
    ) -> Option<isize> {
        pick_new_window_candidate(windows, before, identity, foreground).map(|w| w.hwnd)
    }

    #[test]
    fn known_launch_waits_for_a_match_or_foreground_handoff() {
        let windows = [1, 2].map(|hwnd| WindowCandidate {
            hwnd,
            pid: 42,
            exe_lower: Some("other.exe".into()),
        });
        let before = HashSet::new();
        let mut identity = LaunchIdentity {
            spawned_pid: None,
            expected_exe_lower: Some("target.exe".into()),
        };
        assert_eq!(pick_hwnd(&windows, &before, &identity, 0), None);
        identity.spawned_pid = Some(99);
        assert_eq!(pick_hwnd(&windows, &before, &identity, 3), None);
        identity.spawned_pid = Some(42);
        assert_eq!(pick_hwnd(&windows, &before, &identity, 2), Some(2));
    }

    #[test]
    fn launch_candidate_without_pid() {
        let before = HashSet::from([1]);
        let current = [1, 2, 3].map(|hwnd| WindowCandidate {
            hwnd,
            pid: hwnd as u32,
            exe_lower: None,
        });
        let pick = |windows: &[WindowCandidate], foreground| {
            pick_hwnd(windows, &before, &LaunchIdentity::default(), foreground)
        };
        assert_eq!(pick(&current, 3), Some(3));
        assert_eq!(pick(&current, 0), Some(2));
        assert_eq!(pick(&current, 1), Some(2));
        assert_eq!(pick(&current[..1], 1), None);
    }

    #[test]
    fn picks_spawned_pid_then_expected_exe_then_foreground_then_first_new_window() {
        let before: HashSet<isize> = [10, 20].into_iter().collect();
        let current = vec![
            WindowCandidate {
                hwnd: 10,
                pid: 100,
                exe_lower: Some("old.exe".into()),
            },
            WindowCandidate {
                hwnd: 20,
                pid: 200,
                exe_lower: Some("old2.exe".into()),
            },
            WindowCandidate {
                hwnd: 30,
                pid: 300,
                exe_lower: Some("unrelated.exe".into()),
            },
            WindowCandidate {
                hwnd: 40,
                pid: 400,
                exe_lower: Some("target.exe".into()),
            },
            WindowCandidate {
                hwnd: 50,
                pid: 500,
                exe_lower: Some("target.exe".into()),
            },
        ];

        // Prefers exact spawned PID match even if another new window is foreground
        assert_eq!(
            pick_hwnd(
                &current,
                &before,
                &LaunchIdentity {
                    spawned_pid: Some(400),
                    expected_exe_lower: None
                },
                30,
            ),
            Some(40)
        );
        // Explorer-mediated launch: expected executable beats an unrelated foreground window
        assert_eq!(
            pick_hwnd(
                &current,
                &before,
                &LaunchIdentity {
                    spawned_pid: None,
                    expected_exe_lower: Some("target.exe".into()),
                },
                30,
            ),
            Some(40)
        );
        // Among multiple windows matching expected executable, prefers the foreground one
        assert_eq!(
            pick_hwnd(
                &current,
                &before,
                &LaunchIdentity {
                    spawned_pid: None,
                    expected_exe_lower: Some("target.exe".into()),
                },
                50,
            ),
            Some(50)
        );
        // Falls back to foreground new window when launch identity doesn't match (broker/UWP)
        assert_eq!(
            pick_hwnd(&current, &before, &LaunchIdentity::default(), 40),
            Some(40)
        );
        assert_eq!(
            pick_hwnd(
                &current,
                &before,
                &LaunchIdentity {
                    spawned_pid: Some(999),
                    expected_exe_lower: Some("launcher_stub.exe".into()),
                },
                40,
            ),
            Some(40)
        );
        // Falls back to first newly created window if foreground is an existing window
        assert_eq!(
            pick_hwnd(&current, &before, &LaunchIdentity::default(), 10),
            Some(30)
        );
        // Returns None if no new windows appeared
        assert_eq!(
            pick_hwnd(
                &current[..2],
                &before,
                &LaunchIdentity {
                    spawned_pid: Some(100),
                    expected_exe_lower: None
                },
                10,
            ),
            None
        );
    }

    #[test]
    fn uri_scheme_and_missing_local_path_detection() {
        assert!(has_uri_scheme("https://example.com"));
        assert!(has_uri_scheme(
            "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        ));
        assert!(has_uri_scheme("ms-settings:appsfeatures"));
        assert!(!has_uri_scheme("C:\\Windows\\System32\\cmd.exe"));
        assert!(!has_uri_scheme("wt.exe"));
        assert!(!has_uri_scheme(""));

        let cmd_exe = test_system32_exe("cmd.exe");
        let cmd_exe_str = cmd_exe.to_string_lossy();
        assert!(is_missing_local_path(
            "C:\\wincast_missing_dir_9f2a\\nope.exe"
        ));
        assert!(!is_missing_local_path("shell:AppsFolder\\SomeApp!App"));
        assert!(!is_missing_local_path("https://example.com/path"));
        assert!(!is_missing_local_path("cmd.exe"));
        assert!(!is_missing_local_path(&cmd_exe_str));

        assert_eq!(
            resolve_expected_exe_lower(&cmd_exe_str).as_deref(),
            Some("cmd.exe")
        );
        assert_eq!(
            resolve_expected_exe_lower("WT.EXE").as_deref(),
            Some("wt.exe")
        );
        assert_eq!(
            resolve_expected_exe_lower("https://example.com/app.exe"),
            None
        );
        assert_eq!(
            resolve_expected_exe_lower("shell:AppsFolder\\Foo!App"),
            None
        );

        assert!(find_executable_on_path("cmd.exe").is_some());
        assert!(find_executable_on_path("wincast_definitely_missing_bin_9f2a.exe").is_none());

        let missing = shell_execute_on_monitor(LaunchOptions {
            verb: "open",
            file: "C:\\wincast_missing_dir_9f2a\\nope.exe",
            args: None,
            dir: None,
            target_monitor: 0,
            follow_new_window: false,
        });
        assert!(missing.is_err());
    }

    fn running_explorer_pids() -> HashSet<u32> {
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };

        let mut pids = HashSet::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return pids;
            };
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snap, &mut entry).is_ok() {
                loop {
                    let nul = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = String::from_utf16_lossy(&entry.szExeFile[..nul]);
                    if name.eq_ignore_ascii_case("explorer.exe") {
                        pids.insert(entry.th32ProcessID);
                    }
                    if Process32NextW(snap, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        pids
    }

    fn run_silent_explorer_launch_check(tag: &str) {
        let explorer_pids = running_explorer_pids();
        if explorer_pids.is_empty() {
            return;
        }

        let unique = format!("wincast_launch_ppid_{}_{}", std::process::id(), tag);
        let tmp = std::env::temp_dir();
        let script_path = tmp.join(format!("{unique}.vbs"));
        let out_path = tmp.join(format!("{unique}.txt"));
        let _ = std::fs::remove_file(&out_path);

        let vbs = format!(
            concat!(
                "Set fso = CreateObject(\"Scripting.FileSystemObject\")\r\n",
                "Set wmi = GetObject(\"winmgmts:\\\\.\\root\\cimv2\")\r\n",
                "Set procs = wmi.ExecQuery(\"SELECT ProcessId, ParentProcessId FROM Win32_Process WHERE Name = 'wscript.exe' AND CommandLine LIKE '%{token}%'\")\r\n",
                "For Each p In procs\r\n",
                "  Set f = fso.CreateTextFile(\"{out}\", True)\r\n",
                "  f.Write p.ProcessId & \",\" & p.ParentProcessId\r\n",
                "  f.Close\r\n",
                "Next\r\n",
            ),
            token = unique,
            out = out_path.display(),
        );
        std::fs::write(&script_path, vbs).expect("write probe script");

        let wscript_exe = test_system32_exe("wscript.exe");
        let wscript_str = wscript_exe.to_string_lossy();
        let args = format!("//B //Nologo \"{}\"", script_path.display());
        let outcome = try_shell_execute_via_explorer(
            LaunchOptions {
                verb: "open",
                file: &wscript_str,
                args: Some(&args),
                dir: tmp.to_str(),
                target_monitor: 0,
                follow_new_window: false,
            },
            SW_HIDE,
        );

        let deadline = Instant::now() + Duration::from_secs(6);
        let mut content = None;
        if matches!(outcome, ExplorerLaunchOutcome::Dispatched) {
            while Instant::now() < deadline {
                if let Ok(s) = std::fs::read_to_string(&out_path)
                    && !s.trim().is_empty()
                {
                    content = Some(s);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        let _ = std::fs::remove_file(&script_path);
        let _ = std::fs::remove_file(&out_path);

        match outcome {
            ExplorerLaunchOutcome::Dispatched => {}
            ExplorerLaunchOutcome::Unavailable => return,
            ExplorerLaunchOutcome::DispatchFailed(err) => {
                panic!("explorer launch dispatch failed: {err:?}");
            }
        }
        let raw = content.expect("wscript probe should have written pid,ppid");
        let (child_pid, parent_pid) = raw
            .trim()
            .split_once(',')
            .and_then(|(c, p)| Some((c.parse::<u32>().ok()?, p.parse::<u32>().ok()?)))
            .unwrap_or_else(|| panic!("invalid probe output: {raw:?}"));

        assert_ne!(child_pid, 0);
        assert_ne!(
            parent_pid,
            std::process::id(),
            "launched process must not be parented to wincast"
        );
        assert!(
            explorer_pids.contains(&parent_pid),
            "expected parent PID {parent_pid} to be explorer.exe ({explorer_pids:?})"
        );
    }

    #[test]
    fn com_guard_borrows_an_existing_mta() {
        use windows::Win32::System::Com::COINIT_MULTITHREADED;
        std::thread::spawn(|| {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
                .ok()
                .unwrap();
            for _ in 0..2 {
                let guard = ComApartmentGuard::init_sta().unwrap();
                assert!(!guard.needs_uninit);
            }
            unsafe { CoUninitialize() };
        })
        .join()
        .unwrap();
    }

    #[test]
    fn explorer_launch_parents_child_to_explorer_sta_and_mta() {
        run_silent_explorer_launch_check("sta");

        // Verify `RPC_E_CHANGED_MODE` path when the calling thread is already initialized as MTA.
        let handle = std::thread::spawn(|| {
            use windows::Win32::System::Com::COINIT_MULTITHREADED;
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            run_silent_explorer_launch_check("mta");
            if hr.is_ok() {
                unsafe { CoUninitialize() };
            }
        });
        handle.join().expect("mta thread should succeed");
    }
}
