use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE, HWND, LPARAM, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, GetProcessTimes, IsProcessCritical,
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GWL_EXSTYLE, GetForegroundWindow,
    GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    PostMessageW, SW_RESTORE, SetForegroundWindow, ShowWindow, WM_CLOSE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::providers::Provider;
use crate::providers::kill_process::is_critical_process;

const WINDOW_CACHE_TTL: Duration = Duration::from_millis(1500);
const MAX_PROCESS_IMAGE_PATH_CHARS: usize = 32_768;

#[derive(Debug, Clone)]
pub struct OpenWindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    pub process_name: String,
    pub exe_path: Option<String>,
}

#[derive(Debug, Clone)]
struct WindowEntry {
    hwnd: isize,
    pid: u32,
    title: String,
    process_name: String,
    exe_path: Option<String>,
    creation_time: Option<u64>,
}

impl WindowEntry {
    fn to_info(&self) -> OpenWindowInfo {
        OpenWindowInfo {
            hwnd: self.hwnd,
            pid: self.pid,
            title: self.title.clone(),
            process_name: self.process_name.clone(),
            exe_path: self.exe_path.clone(),
        }
    }
}

pub struct OpenWindowsProvider {
    launcher_hwnd: Arc<AtomicIsize>,
    cache: Mutex<Option<(Instant, Vec<WindowEntry>)>>,
}

impl OpenWindowsProvider {
    pub fn new() -> Self {
        Self {
            launcher_hwnd: Arc::new(AtomicIsize::new(0)),
            cache: Mutex::new(None),
        }
    }

    pub fn with_launcher_hwnd(launcher_hwnd: Arc<AtomicIsize>) -> Self {
        Self {
            launcher_hwnd,
            cache: Mutex::new(None),
        }
    }

    pub fn set_launcher_hwnd(&self, hwnd: isize) {
        self.launcher_hwnd.store(hwnd, Ordering::Relaxed);
        self.invalidate_cache();
    }

    pub fn enumerate(&self) -> Vec<OpenWindowInfo> {
        self.window_entries()
            .iter()
            .map(WindowEntry::to_info)
            .collect()
    }

    fn window_entries(&self) -> Vec<WindowEntry> {
        if let Ok(guard) = self.cache.lock()
            && let Some((cached_at, entries)) = guard.as_ref()
            && cached_at.elapsed() < WINDOW_CACHE_TTL
        {
            return entries.clone();
        }

        let entries = enumerate_visible_windows(self.launcher_hwnd.load(Ordering::Relaxed));
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some((Instant::now(), entries.clone()));
        }
        entries
    }

    fn invalidate_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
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
        let windows = self.window_entries();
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
                id: format!(
                    "win:{}:{}:{}",
                    win.hwnd,
                    win.pid,
                    win.creation_time.unwrap_or(0)
                ),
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
        self.invalidate_cache();
        let (hwnd_raw, pid, expected_creation_time) = parse_window_item_id(item_id)?;
        let hwnd = HWND(hwnd_raw as *mut c_void);

        match action_id {
            "" | "focus" => {
                if let Err(reason) = verify_window_identity(hwnd, pid, expected_creation_time) {
                    return Ok(ExecOutcome::Toast(format!("Cannot focus window: {reason}")));
                }
                if focus_window_robust(hwnd, pid) {
                    self.invalidate_cache();
                    Ok(ExecOutcome::Hide)
                } else {
                    Ok(ExecOutcome::Toast(
                        "Cannot focus window: Windows rejected the foreground request".into(),
                    ))
                }
            }
            "close" => {
                if let Err(reason) = verify_window_identity(hwnd, pid, expected_creation_time) {
                    return Ok(ExecOutcome::Toast(format!("Cannot close window: {reason}")));
                }
                let outcome = close_windows([hwnd], post_close);
                self.invalidate_cache();
                Ok(outcome)
            }
            "quit_app" => {
                if let Err(reason) = verify_window_identity(hwnd, pid, expected_creation_time) {
                    return Ok(ExecOutcome::Toast(format!("Cannot quit app: {reason}")));
                }
                let Some(expected_ct) = expected_creation_time else {
                    return Ok(ExecOutcome::Toast(
                        "Cannot quit app: process identity unavailable; refresh window list".into(),
                    ));
                };
                let Some(target_exe) = query_verified_process_image(pid, expected_ct) else {
                    return Ok(ExecOutcome::Toast(
                        "Cannot quit app: process identity changed; refresh window list".into(),
                    ));
                };
                let all = enumerate_visible_windows(self.launcher_hwnd.load(Ordering::Relaxed));
                // Verify lazily so each check immediately precedes the close request.
                let mut targets = all.iter().filter_map(|w| {
                    let same_pid = w.pid == pid && w.creation_time == expected_creation_time;
                    let same_exe = w
                        .exe_path
                        .as_deref()
                        .is_some_and(|exe| exe.eq_ignore_ascii_case(&target_exe));
                    if !same_pid && !same_exe {
                        return None;
                    }
                    let h = HWND(w.hwnd as *mut c_void);
                    verify_window_identity(h, w.pid, w.creation_time)
                        .ok()
                        .map(|()| h)
                });
                let first = match targets.next() {
                    Some(h) => h,
                    None => {
                        if let Err(reason) =
                            verify_window_identity(hwnd, pid, expected_creation_time)
                        {
                            return Ok(ExecOutcome::Toast(format!("Cannot quit app: {reason}")));
                        }
                        hwnd
                    }
                };
                let outcome = close_windows(std::iter::once(first).chain(targets), post_close);
                self.invalidate_cache();
                Ok(outcome)
            }
            "force_quit" => {
                if pid == unsafe { GetCurrentProcessId() } {
                    return Ok(ExecOutcome::Toast(
                        "Refused to terminate Wincast itself".into(),
                    ));
                }
                if let Err(reason) = verify_window_owner(hwnd, pid) {
                    return Ok(ExecOutcome::Toast(format!(
                        "Cannot force quit process: {reason}"
                    )));
                }
                let Some(expected_ct) = expected_creation_time else {
                    return Ok(ExecOutcome::Toast(
                        "Cannot force quit process: identity unavailable; refresh window list"
                            .into(),
                    ));
                };
                let handle = unsafe {
                    OpenProcess(
                        PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        pid,
                    )
                };
                match handle {
                    Ok(h) => {
                        if query_creation_time_from_handle(h) != Some(expected_ct) {
                            unsafe {
                                let _ = CloseHandle(h);
                            }
                            return Ok(ExecOutcome::Toast(
                                "Process was replaced before termination; list refreshed".into(),
                            ));
                        }
                        let mut is_critical = BOOL(0);
                        let critical_ok =
                            unsafe { IsProcessCritical(h, &mut is_critical as *mut BOOL) }.is_ok();
                        if !critical_ok || is_critical.as_bool() {
                            unsafe {
                                let _ = CloseHandle(h);
                            }
                            return Ok(ExecOutcome::Toast(
                                "Refused to terminate a critical/protected process".into(),
                            ));
                        }
                        let Some(exe_path) = query_image_from_handle(h) else {
                            unsafe {
                                let _ = CloseHandle(h);
                            }
                            return Ok(ExecOutcome::Toast(
                                "Cannot verify process identity before termination".into(),
                            ));
                        };
                        if is_critical_process_path(&exe_path) {
                            unsafe {
                                let _ = CloseHandle(h);
                            }
                            return Ok(ExecOutcome::Toast(
                                "Refused to terminate a critical/protected process".into(),
                            ));
                        }
                        let res = unsafe { TerminateProcess(h, 1) };
                        unsafe {
                            let _ = CloseHandle(h);
                        }
                        match res {
                            Ok(()) => {
                                self.invalidate_cache();
                                Ok(ExecOutcome::RefreshResults)
                            }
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

fn focus_window_robust(hwnd: HWND, pid: u32) -> bool {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = AllowSetForegroundWindow(pid);
        if SetForegroundWindow(hwnd).as_bool() {
            return true;
        }
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let cur_tid = GetCurrentThreadId();
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let focused = SetForegroundWindow(hwnd).as_bool();
        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        focused
    }
}

fn post_close(hwnd: HWND) -> windows::core::Result<()> {
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }
}

fn close_windows(
    targets: impl IntoIterator<Item = HWND>,
    mut post: impl FnMut(HWND) -> windows::core::Result<()>,
) -> ExecOutcome {
    let mut posted = Vec::new();
    let mut failed = 0;
    let mut last_error = None;
    for hwnd in targets {
        match post(hwnd) {
            Ok(()) => posted.push(hwnd),
            Err(err) => {
                failed += 1;
                last_error = Some(err);
            }
        }
    }
    if !posted.is_empty() {
        wait_for_windows_closed(&posted, Duration::from_millis(120));
    }
    match last_error {
        None => ExecOutcome::RefreshResults,
        Some(err) if posted.is_empty() => ExecOutcome::Toast(format!("Cannot close window: {err}")),
        Some(err) => {
            ExecOutcome::RefreshAndToast(format!("Could not close {failed} window(s): {err}"))
        }
    }
}

fn wait_for_windows_closed(hwnds: &[HWND], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let all_gone = hwnds
            .iter()
            .all(|&h| unsafe { !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() });
        if all_gone {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn verify_window_owner(hwnd: HWND, pid: u32) -> std::result::Result<(), &'static str> {
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err("window no longer exists");
    }
    let mut actual_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut actual_pid));
    }
    if actual_pid != pid {
        return Err("window now belongs to a different process");
    }
    Ok(())
}

fn verify_window_identity(
    hwnd: HWND,
    pid: u32,
    expected_creation_time: Option<u64>,
) -> std::result::Result<(), &'static str> {
    verify_window_owner(hwnd, pid)?;
    let Some(expected_ct) = expected_creation_time else {
        return Err("process identity unavailable; refresh window list");
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(|_| "cannot verify process identity")?;
    let actual_ct = query_creation_time_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    if actual_ct != Some(expected_ct) {
        return Err("process was replaced; refresh window list");
    }
    Ok(())
}

fn parse_window_item_id(item_id: &str) -> Result<(isize, u32, Option<u64>)> {
    let mut parts = item_id.split(':');
    let prefix = parts.next();
    let hwnd_str = parts.next();
    let pid_str = parts.next();
    let creation_str = parts.next();
    if prefix != Some("win") {
        return Err(anyhow!("Invalid window item id: {item_id}"));
    }
    if parts.next().is_some() {
        return Err(anyhow!("Invalid window item id: {item_id}"));
    }
    let hwnd = hwnd_str
        .ok_or_else(|| anyhow!("Missing hwnd"))?
        .parse::<isize>()?;
    let pid = pid_str
        .ok_or_else(|| anyhow!("Missing pid"))?
        .parse::<u32>()?;
    let creation_time = match creation_str {
        Some(raw) => {
            let parsed = raw
                .parse::<u64>()
                .map_err(|_| anyhow!("Invalid creation time in window item id: {item_id}"))?;
            (parsed != 0).then_some(parsed)
        }
        None => None,
    };
    Ok((hwnd, pid, creation_time))
}

fn enumerate_visible_windows(skip_hwnd: isize) -> Vec<WindowEntry> {
    struct EnumState {
        skip_hwnd: isize,
        out: Vec<WindowEntry>,
        image_cache: HashMap<u32, Option<String>>,
        creation_cache: HashMap<u32, Option<u64>>,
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
            let exe_path = state
                .image_cache
                .entry(pid)
                .or_insert_with(|| query_process_image(pid))
                .clone();
            let creation_time = *state
                .creation_cache
                .entry(pid)
                .or_insert_with(|| query_process_creation_time(pid));
            let process_name = exe_path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).file_stem())
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("PID {pid}"));

            state.out.push(WindowEntry {
                hwnd: raw,
                pid,
                title,
                process_name,
                exe_path,
                creation_time,
            });
            BOOL(1)
        }
    }

    let mut state = EnumState {
        skip_hwnd,
        out: Vec::new(),
        image_cache: HashMap::new(),
        creation_cache: HashMap::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut state as *mut EnumState as isize),
        );
    }
    state.out
}

fn query_process_image(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let image = query_image_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    image
}

fn query_verified_process_image(pid: u32, expected_creation_time: u64) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    if query_creation_time_from_handle(handle) != Some(expected_creation_time) {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }
    let image = query_image_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    image
}

fn query_process_creation_time(pid: u32) -> Option<u64> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let creation_time = query_creation_time_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    creation_time
}

fn query_creation_time_from_handle(handle: HANDLE) -> Option<u64> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok.is_ok() {
        let raw = ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
        (raw != 0).then_some(raw)
    } else {
        None
    }
}

fn query_image_from_handle(handle: HANDLE) -> Option<String> {
    let mut capacity = 512usize;
    loop {
        let mut buf = vec![0u16; capacity];
        let mut len = capacity as u32;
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

fn is_critical_process_path(path: &str) -> bool {
    let Some(name) = Path::new(path).file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if is_critical_process(name) {
        return true;
    }
    !name.to_ascii_lowercase().ends_with(".exe") && is_critical_process(&format!("{name}.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_missing_window_reports_the_identity_error() {
        use crate::core::storage::Storage;
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let env = ExecEnv::new(0, storage, std::env::temp_dir());
        let provider = OpenWindowsProvider::new();
        let outcome = provider.execute("win:0:7:123", "close", &env).unwrap();
        assert!(
            matches!(outcome, ExecOutcome::Toast(msg) if msg == "Cannot close window: window no longer exists")
        );
    }

    #[test]
    fn rejected_close_reports_the_windows_error() {
        let error = windows::core::Error::from(windows::Win32::Foundation::E_ACCESSDENIED);
        let message = error.to_string();
        let outcome = close_windows([HWND::default()], |_| Err(error.clone()));
        assert!(
            matches!(outcome, ExecOutcome::Toast(msg) if msg == format!("Cannot close window: {message}"))
        );
    }

    #[test]
    fn quit_app_continues_after_a_rejected_close_and_reports_partial_failure() {
        let mut attempts = 0;
        let outcome = close_windows([HWND::default(); 2], |_| {
            attempts += 1;
            if attempts == 1 {
                Err(windows::Win32::Foundation::E_ACCESSDENIED.into())
            } else {
                Ok(())
            }
        });
        assert_eq!(attempts, 2);
        assert!(
            matches!(outcome, ExecOutcome::RefreshAndToast(msg) if msg.contains("Could not close 1 window"))
        );
        assert!(matches!(
            close_windows([HWND::default()], |_| Ok(())),
            ExecOutcome::RefreshResults
        ));
    }

    #[test]
    fn window_item_id_parses_creation_time_and_legacy_format() {
        assert_eq!(parse_window_item_id("win:42:7").unwrap(), (42, 7, None));
        assert_eq!(
            parse_window_item_id("win:42:7:1234").unwrap(),
            (42, 7, Some(1234))
        );
        assert_eq!(parse_window_item_id("win:42:7:0").unwrap(), (42, 7, None));
    }
}
