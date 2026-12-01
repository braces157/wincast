use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CLOAKED,
    DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMSBT_MAINWINDOW, DWMSBT_NONE,
    DWMSBT_TRANSIENTWINDOW, DWMWCP_ROUND, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput,
    VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GWL_EXSTYLE, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible, SW_HIDE, SW_SHOW,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, w};

const TRAY_DEBOUNCE: Duration = Duration::from_millis(150);
const SHOW_BLUR_GRACE: Duration = Duration::from_millis(120);
const DEFAULT_WIDTH: i32 = 920;
const DEFAULT_HEIGHT: i32 = 580;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherSize {
    Compact,
    Default,
    Large,
    /// Legacy alias mapped to `Default` (750x475) during transition.
    Normal,
    /// Legacy alias mapped to `Default` (750x475); split preview never changes window size.
    SplitPreview,
    Custom(i32, i32),
}

impl LauncherSize {
    pub fn logical_dimensions(self) -> (i32, i32) {
        match self {
            Self::Compact => (780, 490),
            Self::Default | Self::Normal | Self::SplitPreview => (DEFAULT_WIDTH, DEFAULT_HEIGHT),
            Self::Large => (1040, 640),
            Self::Custom(w, h) => (w.clamp(560, 1400), h.clamp(320, 1000)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonitorTarget {
    #[default]
    FocusedWindow,
    MouseCursor,
    Primary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackdropMode {
    #[default]
    Acrylic,
    Mica,
    Solid,
}

pub struct WindowHost {
    launcher_hwnd: AtomicIsize,
    previous_hwnd: AtomicIsize,
    current_dpi: AtomicU32,
    logical_open: AtomicBool,
    pause_blur_hide: AtomicBool,
    fixed_size: Mutex<(i32, i32)>,
    monitor_target: Mutex<MonitorTarget>,
    last_blur_hide: Mutex<Option<Instant>>,
    last_shown_at: Mutex<Option<Instant>>,
}

impl WindowHost {
    pub fn new(launcher_hwnd: isize) -> Self {
        Self {
            launcher_hwnd: AtomicIsize::new(launcher_hwnd),
            previous_hwnd: AtomicIsize::new(0),
            current_dpi: AtomicU32::new(0),
            logical_open: AtomicBool::new(false),
            pause_blur_hide: AtomicBool::new(false),
            fixed_size: Mutex::new((DEFAULT_WIDTH, DEFAULT_HEIGHT)),
            monitor_target: Mutex::new(MonitorTarget::FocusedWindow),
            last_blur_hide: Mutex::new(None),
            last_shown_at: Mutex::new(None),
        }
    }

    pub fn set_launcher_hwnd(&self, hwnd: isize) {
        self.launcher_hwnd.store(hwnd, Ordering::SeqCst);
        if hwnd != 0 {
            // SAFETY: Win32 MonitorFromWindow accepts any HWND value and falls back
            // safely to the primary monitor with MONITOR_DEFAULTTONEAREST.
            let hmon = unsafe { MonitorFromWindow(HWND(hwnd as *mut c_void), MONITOR_DEFAULTTONEAREST) };
            let (_, dpi) = monitor_work_area_and_dpi(hmon);
            self.current_dpi.store(dpi, Ordering::SeqCst);
        }
    }

    pub fn set_current_dpi(&self, dpi: u32) {
        if dpi >= 96 {
            self.current_dpi.store(dpi, Ordering::SeqCst);
        }
    }

    pub fn scale_factor_override(&self) -> Option<f32> {
        let dpi = self.current_dpi.load(Ordering::SeqCst);
        (dpi >= 96).then(|| dpi as f32 / 96.0)
    }

    pub fn launcher_hwnd(&self) -> isize {
        self.launcher_hwnd.load(Ordering::SeqCst)
    }

    pub fn previous_hwnd(&self) -> isize {
        self.previous_hwnd.load(Ordering::SeqCst)
    }

    pub fn is_visible(&self) -> bool {
        let hwnd = self.launcher_hwnd();
        if hwnd == 0 {
            return false;
        }
        unsafe { IsWindowVisible(HWND(hwnd as *mut c_void)).as_bool() }
    }

    pub fn set_logical_open(&self, open: bool) {
        self.logical_open.store(open, Ordering::SeqCst);
    }

    pub fn is_logical_open(&self) -> bool {
        self.logical_open.load(Ordering::SeqCst)
    }

    pub fn set_pause_blur_hide(&self, paused: bool) {
        self.pause_blur_hide.store(paused, Ordering::SeqCst);
    }

    pub fn is_blur_hide_paused(&self) -> bool {
        self.pause_blur_hide.load(Ordering::SeqCst)
    }

    pub fn should_hide_on_blur(&self) -> bool {
        self.is_logical_open()
            && self.is_visible()
            && !self.recently_shown()
            && !self.is_blur_hide_paused()
    }

    pub fn set_launcher_size(&self, w: i32, h: i32) {
        let clamped = (w.clamp(560, 1400), h.clamp(320, 1000));
        if let Ok(mut guard) = self.fixed_size.lock() {
            *guard = clamped;
        }
        if self.is_visible() {
            self.apply_current_size_on_current_monitor();
        }
    }

    pub fn launcher_size(&self) -> (i32, i32) {
        self.fixed_size
            .lock()
            .map(|g| *g)
            .unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT))
    }

    pub fn set_monitor_target(&self, target: MonitorTarget) {
        if let Ok(mut guard) = self.monitor_target.lock() {
            *guard = target;
        }
    }

    pub fn monitor_target(&self) -> MonitorTarget {
        self.monitor_target
            .lock()
            .map(|g| *g)
            .unwrap_or(MonitorTarget::FocusedWindow)
    }

    pub fn mark_blur_hide(&self) {
        if let Ok(mut guard) = self.last_blur_hide.lock() {
            *guard = Some(Instant::now());
        }
    }

    pub fn should_ignore_tray_open(&self) -> bool {
        let Ok(guard) = self.last_blur_hide.lock() else {
            return false;
        };
        guard.is_some_and(|t| t.elapsed() < TRAY_DEBOUNCE)
    }

    pub fn recently_shown(&self) -> bool {
        let Ok(guard) = self.last_shown_at.lock() else {
            return false;
        };
        guard.is_some_and(|t| t.elapsed() < SHOW_BLUR_GRACE)
    }

    pub fn snapshot_previous_window(&self) -> isize {
        let launcher = self.launcher_hwnd();
        let fg = unsafe { GetForegroundWindow() };
        let fg_raw = fg.0 as isize;
        if fg_raw != 0 && fg_raw != launcher && !is_shell_or_cloaked(fg) {
            self.previous_hwnd.store(fg_raw, Ordering::SeqCst);
            return fg_raw;
        }
        self.previous_hwnd()
    }

    pub fn show_launcher(&self) {
        let hwnd_raw = self.launcher_hwnd();
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let fg = unsafe { GetForegroundWindow() };
        let fg_raw = fg.0 as isize;
        let has_real_fg = fg_raw != 0 && fg_raw != hwnd_raw && !is_shell_or_cloaked(fg);
        if has_real_fg {
            self.previous_hwnd.store(fg_raw, Ordering::SeqCst);
        }

        let hmon = select_target_monitor(self.monitor_target(), fg, has_real_fg);
        let (work_area, dpi) = monitor_work_area_and_dpi(hmon);
        self.current_dpi.store(dpi, Ordering::SeqCst);
        let (logical_w, logical_h) = self.launcher_size();
        let (x, y, w, h) = compute_placed_rect(work_area, dpi, logical_w, logical_h);

        self.logical_open.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.last_shown_at.lock() {
            *guard = Some(Instant::now());
        }
        unsafe {
            let cur_mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if cur_mon != hmon {
                // Move across monitors first so WM_DPICHANGED settles before final placement.
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            }
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
            let _ = ShowWindow(hwnd, SW_SHOW);
            force_foreground(hwnd);
        }
    }

    pub fn show_on_focused_monitor(&self, _size: LauncherSize) {
        self.show_launcher();
    }

    pub fn resize_launcher(&self, size: LauncherSize) {
        // SplitPreview and Normal never alter the user's fixed window dimensions.
        match size {
            LauncherSize::Normal | LauncherSize::SplitPreview => {}
            LauncherSize::Compact | LauncherSize::Default | LauncherSize::Large | LauncherSize::Custom(..) => {
                let (w, h) = size.logical_dimensions();
                self.set_launcher_size(w, h);
            }
        }
    }

    pub fn hide_launcher(&self) {
        self.logical_open.store(false, Ordering::SeqCst);
        let hwnd_raw = self.launcher_hwnd();
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let _ = ShowWindow(HWND(hwnd_raw as *mut c_void), SW_HIDE);
        }
    }

    fn apply_current_size_on_current_monitor(&self) {
        let hwnd_raw = self.launcher_hwnd();
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let (work_area, dpi) = monitor_work_area_and_dpi(hmon);
        self.current_dpi.store(dpi, Ordering::SeqCst);
        let (logical_w, logical_h) = self.launcher_size();
        let (x, y, w, h) = compute_placed_rect(work_area, dpi, logical_w, logical_h);
        unsafe {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

pub fn configure_window(hwnd: isize, dark_mode: bool) {
    if hwnd == 0 {
        return;
    }
    let hwnd_win = HWND(hwnd as *mut c_void);
    let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    let border_none: u32 = DWMWA_COLOR_NONE;
    let disable_transitions = BOOL::from(true);

    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_BORDER_COLOR,
            (&border_none as *const u32).cast(),
            size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disable_transitions as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
    }

    set_backdrop_mode(hwnd, BackdropMode::Acrylic);
    set_dark_mode(hwnd, dark_mode);

    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd_win, GWL_EXSTYLE);
        let updated = (ex_style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd_win, GWL_EXSTYLE, updated);
        let _ = SetWindowPos(
            hwnd_win,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

pub fn set_backdrop_mode(hwnd: isize, mode: BackdropMode) {
    if hwnd == 0 {
        return;
    }
    let backdrop: DWM_SYSTEMBACKDROP_TYPE = match mode {
        BackdropMode::Acrylic => DWMSBT_TRANSIENTWINDOW,
        BackdropMode::Mica => DWMSBT_MAINWINDOW,
        BackdropMode::Solid => DWMSBT_NONE,
    };
    let hwnd_win = HWND(hwnd as *mut c_void);
    unsafe {
        // Unsupported on Windows 10 (returns E_INVALIDARG); ignore gracefully.
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&backdrop as *const DWM_SYSTEMBACKDROP_TYPE).cast(),
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
    }
}

pub fn apply_backdrop_opacity(hwnd: isize, mode: BackdropMode) {
    set_backdrop_mode(hwnd, mode);
}

pub fn set_dark_mode(hwnd: isize, dark_mode: bool) {
    if hwnd == 0 {
        return;
    }
    let hwnd_win = HWND(hwnd as *mut c_void);
    let flag = BOOL::from(dark_mode);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&flag as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
    }
}

pub fn system_uses_dark_mode() -> bool {
    let mut value: u32 = 0;
    let mut size: u32 = size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    if err.is_ok() { value == 0 } else { true }
}

pub fn bring_to_foreground(hwnd: isize) {
    if hwnd != 0 {
        unsafe { force_foreground(HWND(hwnd as *mut c_void)) };
    }
}

pub fn compute_centered_rect(
    work_area: (i32, i32, i32, i32),
    dpi: u32,
    size: LauncherSize,
) -> (i32, i32, i32, i32) {
    let (logical_w, logical_h) = size.logical_dimensions();
    compute_placed_rect(work_area, dpi, logical_w, logical_h)
}

pub fn compute_placed_rect(
    work_area: (i32, i32, i32, i32),
    dpi: u32,
    logical_w: i32,
    logical_h: i32,
) -> (i32, i32, i32, i32) {
    let (left, top, right, bottom) = work_area;
    let scale = if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 };
    let w = (logical_w as f64 * scale).round() as i32;
    let h = (logical_h as f64 * scale).round() as i32;

    let work_w = (right - left).max(0);
    let work_h = (bottom - top).max(0);

    let mut x = left + (work_w - w) / 2;
    let mut y = top + (work_h - h) / 2;

    if w <= work_w {
        x = x.clamp(left, right - w);
    }
    if h <= work_h {
        y = y.clamp(top, bottom - h);
    } else {
        y = top;
    }

    (x, y, w, h)
}

fn select_target_monitor(
    target: MonitorTarget,
    fg: HWND,
    has_real_fg: bool,
) -> windows::Win32::Graphics::Gdi::HMONITOR {
    match target {
        MonitorTarget::Primary => unsafe {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        },
        MonitorTarget::MouseCursor => {
            let mut cursor = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cursor) };
            unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) }
        }
        MonitorTarget::FocusedWindow => {
            if has_real_fg {
                unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) }
            } else {
                let mut cursor = POINT::default();
                let _ = unsafe { GetCursorPos(&mut cursor) };
                unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) }
            }
        }
    }
}

fn monitor_work_area_and_dpi(
    hmon: windows::Win32::Graphics::Gdi::HMONITOR,
) -> ((i32, i32, i32, i32), u32) {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
        let RECT { left, top, right, bottom } = info.rcWork;
        (left, top, right, bottom)
    } else {
        (0, 0, 1920, 1080)
    };

    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    (work, dpi_x.max(96))
}

fn is_shell_or_cloaked(hwnd: HWND) -> bool {
    let mut class_buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
    if len > 0 {
        let name = String::from_utf16_lossy(&class_buf[..len as usize]);
        if matches!(name.as_str(), "Shell_TrayWnd" | "Progman" | "WorkerW") {
            return true;
        }
    }

    let mut cloaked: u32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    hr.is_ok() && cloaked != 0
}

unsafe fn force_foreground(hwnd: HWND) {
    if unsafe { SetForegroundWindow(hwnd).as_bool() } {
        return;
    }
    let fg = unsafe { GetForegroundWindow() };
    let fg_tid = if fg.0.is_null() { 0 } else { unsafe { GetWindowThreadProcessId(fg, None) } };
    let cur_tid = unsafe { GetCurrentThreadId() };
    let attached = fg_tid != 0
        && fg_tid != cur_tid
        && unsafe { AttachThreadInput(cur_tid, fg_tid, true).as_bool() };
    let _ = unsafe { BringWindowToTop(hwnd) };
    if !unsafe { SetForegroundWindow(hwnd).as_bool() } {
        send_alt_keyup_nudge();
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
    if attached {
        let _ = unsafe { AttachThreadInput(cur_tid, fg_tid, false) };
    }
}

fn send_alt_keyup_nudge() {
    let mk = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VK_MENU, dwFlags: flags, ..Default::default() },
        },
    };
    let input = [mk(KEYEVENTF_EXTENDEDKEY), mk(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
    unsafe {
        let _ = SendInput(&input, size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_rect_100_dpi_dead_center() {
        let (x, y, w, h) = compute_centered_rect((0, 0, 1920, 1040), 96, LauncherSize::Default);
        assert_eq!((w, h), (920, 580));
        assert_eq!(x, (1920 - 920) / 2);
        assert_eq!(y, (1040 - 580) / 2);
    }

    #[test]
    fn split_preview_matches_default_no_resize_jump() {
        assert_eq!(
            LauncherSize::SplitPreview.logical_dimensions(),
            LauncherSize::Default.logical_dimensions()
        );
        assert_eq!(
            LauncherSize::Normal.logical_dimensions(),
            LauncherSize::Default.logical_dimensions()
        );
        assert_eq!(LauncherSize::Compact.logical_dimensions(), (780, 490));
        assert_eq!(LauncherSize::Large.logical_dimensions(), (1040, 640));
    }

    #[test]
    fn centered_rect_150_dpi_large() {
        let (x, y, w, h) = compute_centered_rect((0, 0, 2560, 1400), 144, LauncherSize::Large);
        assert_eq!((w, h), (1560, 960));
        assert_eq!(x, (2560 - 1560) / 2);
        assert_eq!(y, (1400 - 960) / 2);
    }

    #[test]
    fn centered_rect_negative_monitor_and_compact() {
        let (x, y, w, h) = compute_centered_rect((-1080, 48, 0, 1920), 120, LauncherSize::Compact);
        assert_eq!((w, h), (975, 613));
        assert_eq!(x, -1080 + (1080 - 975) / 2);
        assert_eq!(y, 48 + (1872 - 613) / 2);
    }

    #[test]
    fn blur_hide_pause_and_logical_open_state() {
        let host = WindowHost::new(0);
        assert!(!host.should_ignore_tray_open());
        host.mark_blur_hide();
        assert!(host.should_ignore_tray_open());

        assert!(!host.is_logical_open());
        host.set_logical_open(true);
        assert!(host.is_logical_open());

        assert!(!host.is_blur_hide_paused());
        host.set_pause_blur_hide(true);
        assert!(host.is_blur_hide_paused());
        assert!(!host.should_hide_on_blur());

        host.set_launcher_size(840, 540);
        assert_eq!(host.launcher_size(), (840, 540));
        host.resize_launcher(LauncherSize::SplitPreview);
        assert_eq!(host.launcher_size(), (840, 540));
    }
}
