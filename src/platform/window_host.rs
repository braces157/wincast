use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_MAINWINDOW, DWMSBT_NONE,
    DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR, DWMWA_CLOAK, DWMWA_CLOAKED, DWMWA_COLOR_NONE,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmFlush, DwmGetWindowAttribute,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput,
    SetActiveWindow, SetFocus, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GWL_EXSTYLE, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOPMOST, IsWindow,
    IsWindowVisible, SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR, w};

use crate::platform::message_loop::WINCAST_INJECTED_TAG;

const TRAY_DEBOUNCE: Duration = Duration::from_millis(150);
const SHOW_BLUR_GRACE: Duration = Duration::from_millis(250);
const DEFAULT_WIDTH: i32 = 920;
const DEFAULT_HEIGHT: i32 = 580;
const MIN_LAUNCHER_WIDTH: i32 = 560;
const MIN_LAUNCHER_HEIGHT: i32 = 56;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherSize {
    Compact,
    Default,
    Large,
    Normal,
    SplitPreview,
    Custom(i32, i32),
}

impl LauncherSize {
    pub fn logical_dimensions(self) -> (i32, i32) {
        match self {
            Self::Compact => (780, 490),
            Self::Default | Self::Normal | Self::SplitPreview => (DEFAULT_WIDTH, DEFAULT_HEIGHT),
            Self::Large => (1040, 640),
            Self::Custom(w, h) => (
                w.clamp(MIN_LAUNCHER_WIDTH, 1400),
                h.clamp(MIN_LAUNCHER_HEIGHT, 1000),
            ),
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

#[derive(Default)]
struct LauncherVisibility {
    logical_open: AtomicBool,
    focus_received_since_show: AtomicBool,
    pause_blur_hide: AtomicBool,
    cloaked: AtomicBool,
    pending_uncloak: AtomicBool,
    last_blur_hide: Mutex<Option<Instant>>,
    last_shown_at: Mutex<Option<Instant>>,
}

impl LauncherVisibility {
    fn begin_show(&self, already_focused: bool) {
        self.logical_open.store(true, Ordering::SeqCst);
        self.focus_received_since_show
            .store(already_focused, Ordering::SeqCst);
        if let Ok(mut shown) = self.last_shown_at.lock() {
            *shown = Some(Instant::now());
        }
    }

    fn begin_hide(&self) {
        self.logical_open.store(false, Ordering::SeqCst);
        self.focus_received_since_show
            .store(false, Ordering::SeqCst);
        self.pending_uncloak.store(false, Ordering::SeqCst);
    }
}

pub struct WindowHost {
    launcher_hwnd: AtomicIsize,
    previous_hwnd: Mutex<Option<(isize, u32, u32)>>,
    active_monitor: AtomicIsize,
    current_dpi: AtomicU32,
    visibility: LauncherVisibility,
    fixed_size: Mutex<(i32, i32, i32)>,
    monitor_target: Mutex<MonitorTarget>,
}

impl WindowHost {
    pub fn new(launcher_hwnd: isize) -> Self {
        Self {
            launcher_hwnd: AtomicIsize::new(launcher_hwnd),
            previous_hwnd: Mutex::new(None),
            active_monitor: AtomicIsize::new(0),
            current_dpi: AtomicU32::new(0),
            visibility: LauncherVisibility::default(),
            fixed_size: Mutex::new((DEFAULT_WIDTH, DEFAULT_HEIGHT, DEFAULT_HEIGHT)),
            monitor_target: Mutex::new(MonitorTarget::FocusedWindow),
        }
    }

    pub fn set_launcher_hwnd(&self, hwnd: isize) {
        self.launcher_hwnd.store(hwnd, Ordering::SeqCst);
        if hwnd != 0 {
            // SAFETY: MonitorFromWindow accepts any HWND with MONITOR_DEFAULTTONEAREST.
            let hmon =
                unsafe { MonitorFromWindow(HWND(hwnd as *mut c_void), MONITOR_DEFAULTTONEAREST) };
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
        (dpi >= 96).then_some(dpi as f32 / 96.0)
    }

    pub fn launcher_hwnd(&self) -> isize {
        self.launcher_hwnd.load(Ordering::SeqCst)
    }

    pub fn previous_hwnd(&self) -> isize {
        let Ok(mut guard) = self.previous_hwnd.lock() else {
            return 0;
        };
        let Some((hwnd_raw, pid, tid)) = *guard else {
            return 0;
        };
        if hwnd_raw == 0 {
            *guard = None;
            return 0;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        // SAFETY: `IsWindow` validates the handle; `GetWindowThreadProcessId` writes the PID
        // and returns the owning thread ID.
        let valid = unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                false
            } else {
                let mut current_pid = 0u32;
                let current_tid = GetWindowThreadProcessId(hwnd, Some(&mut current_pid));
                current_pid == pid && current_tid == tid
            }
        };
        if valid {
            hwnd_raw
        } else {
            *guard = None;
            0
        }
    }

    pub fn active_monitor(&self) -> isize {
        let saved = self.active_monitor.load(Ordering::SeqCst);
        if saved != 0 {
            return saved;
        }
        let hwnd = self.launcher_hwnd();
        if hwnd != 0 {
            // SAFETY: `MonitorFromWindow` accepts any HWND and returns a valid HMONITOR.
            return unsafe { MonitorFromWindow(HWND(hwnd as *mut c_void), MONITOR_DEFAULTTONEAREST) }
                .0 as isize;
        }
        self.current_target_monitor()
    }

    pub fn current_target_monitor(&self) -> isize {
        // SAFETY: `GetForegroundWindow` takes no arguments and returns a handle or null.
        let fg = unsafe { GetForegroundWindow() };
        let fg_raw = fg.0 as isize;
        let launcher = self.launcher_hwnd();
        let has_real_fg = fg_raw != 0 && fg_raw != launcher && !is_shell_or_cloaked(fg);
        select_target_monitor(self.monitor_target(), fg, has_real_fg).0 as isize
    }

    pub fn is_visible(&self) -> bool {
        let hwnd = self.launcher_hwnd();
        if hwnd == 0 {
            return false;
        }
        unsafe { IsWindowVisible(HWND(hwnd as *mut c_void)).as_bool() }
    }

    pub fn set_logical_open(&self, open: bool) {
        self.visibility.logical_open.store(open, Ordering::SeqCst);
    }

    pub fn is_logical_open(&self) -> bool {
        self.visibility.logical_open.load(Ordering::SeqCst)
    }

    pub fn set_pause_blur_hide(&self, paused: bool) {
        self.visibility
            .pause_blur_hide
            .store(paused, Ordering::SeqCst);
    }

    pub fn is_blur_hide_paused(&self) -> bool {
        self.visibility.pause_blur_hide.load(Ordering::SeqCst)
    }

    pub fn set_cloaked(&self, cloaked: bool) {
        self.visibility.cloaked.store(cloaked, Ordering::SeqCst);
        if !cloaked {
            self.visibility
                .pending_uncloak
                .store(false, Ordering::SeqCst);
        }
        set_window_cloaked(self.launcher_hwnd(), cloaked);
    }

    pub fn take_pending_uncloak(&self) -> bool {
        self.visibility
            .pending_uncloak
            .swap(false, Ordering::SeqCst)
    }

    pub fn uncloak_if_open(&self) {
        self.visibility
            .pending_uncloak
            .store(false, Ordering::SeqCst);
        if self.is_logical_open() && self.visibility.cloaked.swap(false, Ordering::SeqCst) {
            // SAFETY: DwmFlush takes no pointers or handles and safely returns an HRESULT
            // (ignored if DWM composition is unavailable). Waiting here ensures DWM has
            // latched the freshly presented software framebuffer before uncloaking.
            unsafe {
                let _ = DwmFlush();
            }
            set_window_cloaked(self.launcher_hwnd(), false);
        }
    }

    pub fn mark_focused(&self) {
        if self.is_logical_open() {
            self.visibility
                .focus_received_since_show
                .store(true, Ordering::SeqCst);
        }
    }

    pub fn has_received_focus_since_show(&self) -> bool {
        self.visibility
            .focus_received_since_show
            .load(Ordering::SeqCst)
    }

    pub fn should_hide_on_blur(&self) -> bool {
        self.is_logical_open()
            && self.is_visible()
            && !self.recently_shown()
            && !self.is_blur_hide_paused()
            && self.has_received_focus_since_show()
    }

    pub fn set_launcher_size(&self, w: i32, h: i32) {
        self.set_launcher_geometry(w, h, h);
    }

    pub fn set_launcher_geometry(&self, w: i32, h: i32, anchor_h: i32) {
        let clamped_w = w.clamp(MIN_LAUNCHER_WIDTH, 1400);
        let clamped_h = h.clamp(MIN_LAUNCHER_HEIGHT, 1000);
        let clamped_anchor = anchor_h.clamp(clamped_h, 1000);
        let next = (clamped_w, clamped_h, clamped_anchor);
        let changed = if let Ok(mut guard) = self.fixed_size.lock() {
            let diff = *guard != next;
            *guard = next;
            diff
        } else {
            false
        };
        if changed && self.is_visible() && self.is_logical_open() {
            self.place_on_current_monitor();
        }
    }

    pub fn launcher_size(&self) -> (i32, i32) {
        let (w, h, _) = self.launcher_geometry();
        (w, h)
    }

    pub fn launcher_geometry(&self) -> (i32, i32, i32) {
        self.fixed_size.lock().map(|g| *g).unwrap_or((
            DEFAULT_WIDTH,
            DEFAULT_HEIGHT,
            DEFAULT_HEIGHT,
        ))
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
        if let Ok(mut guard) = self.visibility.last_blur_hide.lock() {
            *guard = Some(Instant::now());
        }
    }

    pub fn should_ignore_tray_open(&self) -> bool {
        let Ok(guard) = self.visibility.last_blur_hide.lock() else {
            return false;
        };
        guard.is_some_and(|t| t.elapsed() < TRAY_DEBOUNCE)
    }

    pub fn recently_shown(&self) -> bool {
        let Ok(guard) = self.visibility.last_shown_at.lock() else {
            return false;
        };
        guard.is_some_and(|t| t.elapsed() < SHOW_BLUR_GRACE)
    }

    fn remember_previous_window(&self, hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        // SAFETY: `GetWindowThreadProcessId` writes the PID and returns the owning thread ID.
        let (pid, tid) = unsafe {
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            (pid, tid)
        };
        if pid == 0 || tid == 0 {
            return;
        }
        if let Ok(mut guard) = self.previous_hwnd.lock() {
            *guard = Some((hwnd_raw, pid, tid));
        }
    }

    pub fn snapshot_previous_window(&self) -> isize {
        let launcher = self.launcher_hwnd();
        let fg = unsafe { GetForegroundWindow() };
        let fg_raw = fg.0 as isize;
        if fg_raw != 0 && fg_raw != launcher && !is_shell_or_cloaked(fg) {
            self.remember_previous_window(fg_raw);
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
            self.remember_previous_window(fg_raw);
        }

        let hmon = select_target_monitor(self.monitor_target(), fg, has_real_fg);
        self.active_monitor.store(hmon.0 as isize, Ordering::SeqCst);
        let (x, y, w, h) = self.rect_on(hmon);

        self.visibility.begin_show(fg_raw == hwnd_raw);
        let needs_cloak = !self.is_visible() || self.visibility.cloaked.load(Ordering::SeqCst);
        if needs_cloak {
            self.visibility.cloaked.store(true, Ordering::SeqCst);
            set_window_cloaked(hwnd_raw, true);
        }
        unsafe {
            if monitor_of(hwnd) != hmon {
                // Move across monitors first so WM_DPICHANGED settles before final placement.
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            }
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
            let _ = ShowWindow(hwnd, SW_SHOW);
            force_foreground(hwnd);
            if GetForegroundWindow() == hwnd {
                self.visibility
                    .focus_received_since_show
                    .store(true, Ordering::SeqCst);
            }
        }
        if needs_cloak {
            self.visibility
                .pending_uncloak
                .store(true, Ordering::SeqCst);
        }
    }

    pub fn resize_launcher(&self, size: LauncherSize) {
        match size {
            LauncherSize::Normal | LauncherSize::SplitPreview => {}
            LauncherSize::Compact
            | LauncherSize::Default
            | LauncherSize::Large
            | LauncherSize::Custom(..) => {
                let (w, h) = size.logical_dimensions();
                self.set_launcher_size(w, h);
            }
        }
    }

    pub fn hide_launcher(&self) {
        self.visibility.begin_hide();
        let hwnd_raw = self.launcher_hwnd();
        if hwnd_raw == 0 {
            return;
        }
        self.visibility.cloaked.store(true, Ordering::SeqCst);
        set_window_cloaked(hwnd_raw, true);
        unsafe {
            let _ = ShowWindow(HWND(hwnd_raw as *mut c_void), SW_HIDE);
        }
    }

    pub fn place_on_current_monitor(&self) {
        let hwnd_raw = self.launcher_hwnd();
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let (x, y, w, h) = self.rect_on(monitor_of(hwnd));
        unsafe {
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Where the launcher belongs on this monitor, in pixels.
    fn rect_on(&self, hmon: HMONITOR) -> (i32, i32, i32, i32) {
        let (work_area, dpi) = monitor_work_area_and_dpi(hmon);
        self.current_dpi.store(dpi, Ordering::SeqCst);
        let (logical_w, logical_h, anchor_h) = self.launcher_geometry();
        compute_anchored_rect(work_area, dpi, logical_w, logical_h, anchor_h)
    }
}

fn monitor_of(hwnd: HWND) -> HMONITOR {
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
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

    set_window_cloaked(hwnd, true);
    set_backdrop_mode(hwnd, BackdropMode::Acrylic);
    set_dark_mode(hwnd, dark_mode);
    apply_tool_window_style(hwnd);
}

/// Keeps the launcher out of the taskbar and Alt-Tab. winit rewrites both style words
/// whenever its own visibility flag changes, so this must follow every Slint show or hide.
pub fn apply_tool_window_style(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let hwnd_win = HWND(hwnd as *mut c_void);
    // SAFETY: Both calls only read or write style bits of our own window and tolerate a
    // stale handle by failing.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd_win, GWL_EXSTYLE);
        let updated = tool_window_ex_style(ex_style);
        if updated == ex_style {
            return;
        }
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

fn tool_window_ex_style(ex_style: isize) -> isize {
    (ex_style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize)
}

pub fn set_window_cloaked(hwnd: isize, cloaked: bool) {
    if hwnd == 0 {
        return;
    }
    let hwnd_win = HWND(hwnd as *mut c_void);
    let flag = BOOL::from(cloaked);
    // SAFETY: `hwnd` is non-zero and `&flag` points to a valid `BOOL` with exact byte size
    // `size_of::<BOOL>()` as required by `DWMWA_CLOAK`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd_win,
            DWMWA_CLOAK,
            (&flag as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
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
    compute_anchored_rect(work_area, dpi, logical_w, logical_h, logical_h)
}

pub fn compute_anchored_rect(
    work_area: (i32, i32, i32, i32),
    dpi: u32,
    logical_w: i32,
    logical_h: i32,
    anchor_logical_h: i32,
) -> (i32, i32, i32, i32) {
    const MARGIN: f64 = 16.0;
    let (left, top, right, bottom) = work_area;
    let scale = if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 };
    let work_w = (right - left).max(0);
    let work_h = (bottom - top).max(0);

    // A portrait monitor can be narrower than the launcher.
    let margins = (2.0 * MARGIN * scale).round() as i32;
    let fit = |logical: i32, room: i32| {
        let wanted = (logical as f64 * scale).round() as i32;
        if wanted <= room {
            wanted
        } else {
            (room - margins).max(1)
        }
    };
    let w = fit(logical_w, work_w);
    let h = fit(logical_h, work_h);
    let anchor_h = fit(anchor_logical_h.max(logical_h), work_h);

    let mut x = left + (work_w - w) / 2;
    let mut y = top + (work_h - anchor_h) / 2;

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

fn select_target_monitor(target: MonitorTarget, fg: HWND, has_real_fg: bool) -> HMONITOR {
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

fn monitor_work_area_and_dpi(hmon: HMONITOR) -> ((i32, i32, i32, i32), u32) {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
        let RECT {
            left,
            top,
            right,
            bottom,
        } = info.rcWork;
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
        if matches!(name.as_str(), "Shell_TrayWnd" | "Progman" | "WorkerW")
            || is_shell_host_window(hwnd, &name)
        {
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

/// Returns true for the Windows Start Menu / Search / Shell experience host windows that
/// briefly activate (for example under UIPI over an elevated window) and must not be treated
/// as the user's previous foreground app.
fn is_shell_host_window(hwnd: HWND, class_name: &str) -> bool {
    if !matches!(
        class_name,
        "Windows.UI.Core.CoreWindow" | "ApplicationFrameWindow"
    ) {
        return false;
    }
    let mut pid = 0u32;
    // SAFETY: `hwnd` is a window handle; `GetWindowThreadProcessId` writes the owning PID.
    // The process handle is closed before returning and `QueryFullProcessImageNameW` writes
    // at most `len` UTF-16 code units into `buf`.
    unsafe {
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 || pid == 0 {
            return false;
        }
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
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
            return false;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        is_shell_host_exe_path(&full)
    }
}

fn is_shell_host_exe_path(path: &str) -> bool {
    let file_name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    [
        "StartMenuExperienceHost.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "ShellExperienceHost.exe",
    ]
    .iter()
    .any(|name| file_name.eq_ignore_ascii_case(name))
}

unsafe fn force_foreground(hwnd: HWND) {
    let _ = unsafe { AllowSetForegroundWindow(std::process::id()) };
    if unsafe { SetForegroundWindow(hwnd).as_bool() } && unsafe { GetForegroundWindow() == hwnd } {
        return;
    }
    let fg = unsafe { GetForegroundWindow() };
    let fg_tid = if fg.0.is_null() {
        0
    } else {
        unsafe { GetWindowThreadProcessId(fg, None) }
    };
    let cur_tid = unsafe { GetCurrentThreadId() };
    let attached = fg_tid != 0
        && fg_tid != cur_tid
        && unsafe { AttachThreadInput(cur_tid, fg_tid, true).as_bool() };
    let _ = unsafe { BringWindowToTop(hwnd) };
    if attached {
        let _ = unsafe { SetActiveWindow(hwnd) };
        let _ = unsafe { SetFocus(Some(hwnd)) };
    }
    for attempt in 0..3 {
        let _ = unsafe { SetForegroundWindow(hwnd) };
        if unsafe { GetForegroundWindow() == hwnd } {
            break;
        }
        if attempt == 0 {
            send_alt_keyup_nudge();
        }
    }
    if attached {
        let _ = unsafe { AttachThreadInput(cur_tid, fg_tid, false) };
    }
}

fn send_alt_keyup_nudge() {
    send_alt_pair(|inputs| unsafe { SendInput(inputs, size_of::<INPUT>() as i32) });
}

fn send_alt_pair(mut send: impl FnMut(&[INPUT]) -> u32) {
    let mk = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_MENU,
                dwFlags: flags,
                dwExtraInfo: WINCAST_INJECTED_TAG,
                ..Default::default()
            },
        },
    };
    let input = [
        mk(KEYEVENTF_EXTENDEDKEY),
        mk(KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    if send(&input) == 1 {
        // Only Alt-down reached the input queue. Retry just its matching release.
        send(&input[1..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_alt_nudge_retries_only_keyup() {
        for sent in [0, 1, 2] {
            let mut calls = 0;
            send_alt_pair(|inputs| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(inputs.len(), 2);
                    return sent;
                }
                assert_eq!(inputs.len(), 1);
                // SAFETY: The nudge builds only keyboard inputs.
                let key = unsafe { inputs[0].Anonymous.ki };
                assert_eq!(key.wVk, VK_MENU);
                assert_eq!(key.dwFlags, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
                assert_eq!(key.dwExtraInfo, WINCAST_INJECTED_TAG);
                1
            });
            assert_eq!(calls, if sent == 1 { 2 } else { 1 });
        }
    }

    #[test]
    fn shell_host_exe_path_matches_start_search_and_shell_experience_hosts() {
        for path in [
            r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe",
            r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe",
            r"C:\Windows\SystemApps\ShellExperienceHost_cw5n1h2txyewy\ShellExperienceHost.exe",
            r"C:\Windows\SystemApps\Microsoft.Windows.Search_cw5n1h2txyewy\SearchApp.exe",
            r"c:\windows\systemapps\microsoft.windows.startmenuexperiencehost_cw5n1h2txyewy\startmenuexperiencehost.EXE",
            r"C:\WINDOWS\SystemApps\SearchHost.exe",
            "searchapp.exe",
        ] {
            assert!(is_shell_host_exe_path(path), "expected shell host: {path}");
        }
        for path in [
            r"C:\Users\dev\AppData\Local\Programs\Microsoft VS Code\Code.exe",
            r"C:\Windows\explorer.exe",
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\SystemApps\SomeOtherHost\SomeOtherHost.exe",
            "",
        ] {
            assert!(!is_shell_host_exe_path(path), "expected normal app: {path}");
        }
    }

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
    fn launcher_shrinks_to_a_monitor_that_is_too_small() {
        // A portrait screen at 125 % with the taskbar on its side.
        let work = (-1022, 10, -10, 1910);
        let (x, y, w, h) = compute_centered_rect(work, 120, LauncherSize::Default);
        assert_eq!((w, h), (1012 - 40, 725));
        assert_eq!((x, y), (-1022 + 20, 10 + (1900 - 725) / 2));

        let low = compute_centered_rect((0, 0, 1366, 720), 120, LauncherSize::Default);
        assert_eq!(low, (108, 20, 1150, 680));
    }

    #[test]
    fn hiding_clears_focus_and_pending_uncloak() {
        let host = WindowHost::new(0);
        host.visibility.begin_show(true);
        host.visibility
            .pending_uncloak
            .store(true, Ordering::SeqCst);
        assert!(host.has_received_focus_since_show());
        host.hide_launcher();
        assert!(!host.is_logical_open());
        assert!(!host.has_received_focus_since_show());
        assert!(!host.take_pending_uncloak());
    }

    #[test]
    fn blur_hide_pause_and_logical_open_state() {
        let host = WindowHost::new(0);
        assert!(!host.should_ignore_tray_open());
        host.mark_blur_hide();
        assert!(host.should_ignore_tray_open());

        assert!(!host.is_logical_open());
        assert!(!host.has_received_focus_since_show());
        host.mark_focused();
        assert!(!host.has_received_focus_since_show());
        host.set_logical_open(true);
        assert!(host.is_logical_open());
        host.mark_focused();
        assert!(host.has_received_focus_since_show());
        host.hide_launcher();
        assert!(!host.has_received_focus_since_show());
        host.set_logical_open(true);

        assert!(!host.is_blur_hide_paused());
        host.set_pause_blur_hide(true);
        assert!(host.is_blur_hide_paused());
        assert!(!host.should_hide_on_blur());

        host.set_launcher_size(840, 540);
        assert_eq!(host.launcher_size(), (840, 540));
        host.resize_launcher(LauncherSize::SplitPreview);
        assert_eq!(host.launcher_size(), (840, 540));

        host.set_launcher_geometry(720, 56, 580);
        assert_eq!(host.launcher_geometry(), (720, 56, 580));
        assert_eq!(host.launcher_size(), (720, 56));
    }

    #[test]
    fn tool_window_style_replaces_the_taskbar_style_winit_restores() {
        let app = WS_EX_APPWINDOW.0 as isize;
        let tool = WS_EX_TOOLWINDOW.0 as isize;
        let accept_files = 0x10;
        let restyled = tool_window_ex_style(app | accept_files);
        assert_eq!(restyled, tool | accept_files);
        assert_eq!(tool_window_ex_style(restyled), restyled);
    }

    #[test]
    fn anchored_rect_pins_top_y_across_simple_mode_states() {
        let work = (0, 0, 1920, 1040);
        let collapsed = compute_anchored_rect(work, 96, 720, 56, 580);
        let expanded = compute_anchored_rect(work, 96, 720, 480, 580);
        let full = compute_anchored_rect(work, 96, 920, 580, 580);

        assert_eq!(collapsed.1, full.1);
        assert_eq!(expanded.1, full.1);
        assert_eq!(collapsed.0, expanded.0);
        assert_eq!((collapsed.2, collapsed.3), (720, 56));
        assert_eq!((expanded.2, expanded.3), (720, 480));

        let collapsed_hi = compute_anchored_rect((0, 0, 2560, 1400), 144, 720, 56, 580);
        let expanded_hi = compute_anchored_rect((0, 0, 2560, 1400), 144, 720, 480, 580);
        assert_eq!(collapsed_hi.1, expanded_hi.1);
        assert_eq!(collapsed_hi.0, expanded_hi.0);
        assert_eq!((collapsed_hi.2, collapsed_hi.3), (1080, 84));
        assert_eq!((expanded_hi.2, expanded_hi.3), (1080, 720));
    }
}
