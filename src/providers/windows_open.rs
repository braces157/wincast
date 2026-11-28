use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GWL_EXSTYLE,
    GetForegroundWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, PostMessageW, SW_RESTORE, SetForegroundWindow, ShowWindow, WM_CLOSE,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::providers::Provider;

#[derive(Debug, Clone)]
pub struct OpenWindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub process_name: String,
    pub exe_path: Option<String>,
}

pub struct OpenWindowsProvider {
    launcher_hwnd: Arc<AtomicIsize>,
}

impl OpenWindowsProvider {
    pub fn new() -> Self {
        Self {
            launcher_hwnd: Arc::new(AtomicIsize::new(0)),
        }
    }

    pub fn with_launcher_hwnd(launcher_hwnd: Arc<AtomicIsize>) -> Self {
        Self { launcher_hwnd }
    }

    pub fn set_launcher_hwnd(&self, hwnd: isize) {
        self.launcher_hwnd.store(hwnd, Ordering::Relaxed);
    }

    pub fn enumerate(&self) -> Vec<OpenWindowInfo> {
        enumerate_visible_windows(self.launcher_hwnd.load(Ordering::Relaxed))
    }
}

impl Default for OpenWindowsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for OpenWindowsProvider {
    fn id(&self) -> &'static str {
        "windows_open"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root | ViewMode::WindowManager)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !self.supports_mode(&ctx.mode) || ctx.is_cancelled() {
            return Vec::new();
        }
        let q = ctx.query.trim().to_lowercase();
        let windows = self.enumerate();
        let mut results = Vec::new();

        for win in windows {
            if ctx.is_cancelled() {
                break;
            }
            let title_lower = win.title.to_lowercase();
            let proc_lower = win.process_name.to_lowercase();
            let score = if q.is_empty() {
                if matches!(ctx.mode, ViewMode::WindowManager) {
                    250
                } else {
                    150
                }
            } else if title_lower.starts_with(&q) || proc_lower.starts_with(&q) {
                750
            } else if title_lower.contains(&q) || proc_lower.contains(&q) {
                550
            } else {
                continue;
            };

            let icon = win
                .exe_path
                .clone()
                .map(IconSource::ShellPath)
                .unwrap_or_else(|| IconSource::Symbol("open_window".into()));

            results.push(ResultItem {
                id: format!("win:{}:{}", win.hwnd, win.pid),
                provider_id: self.id(),
                title: win.title,
                subtitle: format!("{} · PID {}", win.process_name, win.pid),
                badge: "Window".into(),
                icon,
                score,
                preview: PreviewContent::None,
                actions: vec![
                    ActionItem::new("focus", "Focus Window", "Enter"),
                    ActionItem::new("close", "Close Window", "Ctrl+W"),
                    ActionItem::new("quit_app", "Quit All Windows of App", "Ctrl+Q"),
                    ActionItem::destructive("force_quit", "Force Quit Process", "Ctrl+Shift+Q"),
                ],
                keywords: vec![proc_lower, "window".into(), "switch".into()],
            });
        }
        results
    }

    fn execute(&self, item_id: &str, action_id: &str, _env: &ExecEnv) -> Result<ExecOutcome> {
        let (hwnd_raw, pid) = parse_window_item_id(item_id)?;
        let hwnd = HWND(hwnd_raw as *mut c_void);

        match action_id {
            "" | "focus" => {
                focus_window_robust(hwnd);
                Ok(ExecOutcome::Hide)
            }
            "close" => {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                wait_for_windows_closed(&[hwnd], Duration::from_millis(120));
                Ok(ExecOutcome::RefreshResults)
            }
            "quit_app" => {
                let target_exe = query_process_image(pid);
                let all = self.enumerate();
                let mut closed_hwnds = Vec::new();
                for w in all {
                    let same_app = w.pid == pid
                        || (target_exe.is_some() && w.exe_path == target_exe);
                    if same_app {
                        let h = HWND(w.hwnd as *mut c_void);
                        unsafe {
                            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        closed_hwnds.push(h);
                    }
                }
                if closed_hwnds.is_empty() {
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    closed_hwnds.push(hwnd);
                }
                wait_for_windows_closed(&closed_hwnds, Duration::from_millis(120));
                Ok(ExecOutcome::RefreshResults)
            }
            "force_quit" => {
                let handle = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) };
                match handle {
                    Ok(h) => {
                        let res = unsafe { TerminateProcess(h, 1) };
                        unsafe {
                            let _ = CloseHandle(h);
                        }
                        match res {
                            Ok(()) => Ok(ExecOutcome::RefreshResults),
                            Err(_) => Ok(ExecOutcome::Toast(
                                "Cannot terminate process (insufficient privileges)".into(),
                            )),
                        }
                    }
                    Err(_) => Ok(ExecOutcome::Toast(
                        "Cannot terminate elevated/protected process".into(),
                    )),
                }
            }
            other => Err(anyhow!("Unknown open-windows action: {other}")),
        }
    }
}

fn focus_window_robust(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let cur_tid = GetCurrentThreadId();
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn wait_for_windows_closed(hwnds: &[HWND], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let all_gone = hwnds.iter().all(|&h| unsafe {
            !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool()
        });
        if all_gone {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn parse_window_item_id(item_id: &str) -> Result<(isize, u32)> {
    let mut parts = item_id.split(':');
    let prefix = parts.next();
    let hwnd_str = parts.next();
    let pid_str = parts.next();
    if prefix != Some("win") {
        return Err(anyhow!("Invalid window item id: {item_id}"));
    }
    let hwnd = hwnd_str
        .ok_or_else(|| anyhow!("Missing hwnd"))?
        .parse::<isize>()?;
    let pid = pid_str
        .ok_or_else(|| anyhow!("Missing pid"))?
        .parse::<u32>()?;
    Ok((hwnd, pid))
}

fn enumerate_visible_windows(skip_hwnd: isize) -> Vec<OpenWindowInfo> {
    struct EnumState {
        skip_hwnd: isize,
        out: Vec<OpenWindowInfo>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let state = &mut *(lparam.0 as *mut EnumState);
            let raw = hwnd.0 as isize;
            if raw == 0 || raw == state.skip_hwnd {
                return BOOL(1);
            }
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            let mut cloaked: u32 = 0;
            let dwm_res = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
            );
            if dwm_res.is_ok() && cloaked != 0 {
                return BOOL(1);
            }

            let mut title_buf = [0u16; 512];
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
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return BOOL(1);
            }
            let exe_path = query_process_image(pid);
            let process_name = exe_path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).file_stem())
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("PID {pid}"));

            state.out.push(OpenWindowInfo {
                hwnd: raw,
                pid,
                title,
                process_name,
                exe_path,
            });
            BOOL(1)
        }
    }

    let mut state = EnumState {
        skip_hwnd,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut state as *mut EnumState as isize));
    }
    state.out
}

fn query_process_image(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let res = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    res.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}
