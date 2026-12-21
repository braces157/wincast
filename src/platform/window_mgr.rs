use std::ffi::c_void;
use std::mem::size_of;

use anyhow::Result;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsWindow, IsZoomed, SHOW_WINDOW_CMD, SW_MAXIMIZE, SW_RESTORE, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowPos, ShowWindow,
};
use windows::core::{BOOL, HRESULT};

use crate::platform::paste::{is_current_process_elevated, is_window_elevated};

const ADMIN_SNAP_MSG: &str = "Cannot move Admin window (target window is elevated)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapAction {
    LeftHalf,
    RightHalf,
    TopHalf,
    BottomHalf,
    FirstThird,
    CenterThird,
    LastThird,
    FirstTwoThirds,
    LastTwoThirds,
    Center70,
    Maximize,
    NextMonitor,
    PrevMonitor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapOutcome {
    Snapped,
    AdminBlocked(String),
    NoTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameInsets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub fn compute_snap_rect(work: Rect, action: SnapAction) -> Rect {
    let (l, t, r, b) = (work.left, work.top, work.right, work.bottom);
    let (w, h) = (work.width(), work.height());
    let (half_w, half_h) = (w / 2, h / 2);
    let (t1, t2) = (w / 3, (w * 2) / 3);

    match action {
        SnapAction::LeftHalf => Rect::new(l, t, l + half_w, b),
        SnapAction::RightHalf => Rect::new(l + half_w, t, r, b),
        SnapAction::TopHalf => Rect::new(l, t, r, t + half_h),
        SnapAction::BottomHalf => Rect::new(l, t + half_h, r, b),
        SnapAction::FirstThird => Rect::new(l, t, l + t1, b),
        SnapAction::CenterThird => Rect::new(l + t1, t, l + t2, b),
        SnapAction::LastThird => Rect::new(l + t2, t, r, b),
        SnapAction::FirstTwoThirds => Rect::new(l, t, l + t2, b),
        SnapAction::LastTwoThirds => Rect::new(l + t1, t, r, b),
        SnapAction::Center70 => {
            let cw = (w as f64 * 0.70).round() as i32;
            let ch = (h as f64 * 0.70).round() as i32;
            let (dx, dy) = ((w - cw) / 2, (h - ch) / 2);
            Rect::new(l + dx, t + dy, l + dx + cw, t + dy + ch)
        }
        SnapAction::Maximize | SnapAction::NextMonitor | SnapAction::PrevMonitor => work,
    }
}

pub fn compensate_frame_insets(target: Rect, insets: FrameInsets) -> Rect {
    Rect::new(
        target.left - insets.left,
        target.top - insets.top,
        target.right + insets.right,
        target.bottom + insets.bottom,
    )
}

fn position_visible_rect(
    hwnd: HWND,
    desired: Rect,
    insets: FrameInsets,
    recheck_insets: bool,
) -> windows::core::Result<()> {
    let adjusted = compensate_frame_insets(desired, insets);
    // SAFETY: `hwnd` is a validated window handle and `adjusted` is a computed rectangle.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            adjusted.left,
            adjusted.top,
            adjusted.width(),
            adjusted.height(),
            SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
    }
    if recheck_insets {
        // Cross-DPI moves can change the non-client frame after WM_DPICHANGED.
        // Re-query on the destination monitor and compensate again if it changed.
        let actual_insets = query_frame_insets(hwnd);
        if actual_insets != insets {
            let corrected = compensate_frame_insets(desired, actual_insets);
            // SAFETY: Best-effort second pass on the same validated window.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    corrected.left,
                    corrected.top,
                    corrected.width(),
                    corrected.height(),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
    }
    Ok(())
}

pub fn monitor_count() -> usize {
    enumerate_monitors().len()
}

pub fn move_window_to_monitor(target_hwnd: isize, target_monitor: isize) -> Result<SnapOutcome> {
    if target_hwnd == 0 || target_monitor == 0 {
        return Ok(SnapOutcome::NoTarget);
    }
    let hwnd = HWND(target_hwnd as *mut c_void);
    // SAFETY: `IsWindow` safely validates any HWND value.
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Ok(SnapOutcome::NoTarget);
    }
    if !is_current_process_elevated() && is_window_elevated(target_hwnd) {
        return Ok(SnapOutcome::AdminBlocked(ADMIN_SNAP_MSG.to_string()));
    }

    // SAFETY: `MonitorFromWindow` accepts any HWND and returns a valid HMONITOR.
    let current_mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if current_mon.0 as isize == target_monitor {
        return Ok(SnapOutcome::Snapped);
    }

    let dst_work = monitor_work_rect(HMONITOR(target_monitor as *mut c_void));
    position_window(hwnd, current_mon, dst_work, None)
}

pub fn apply_snap(target_hwnd: isize, action: SnapAction) -> Result<SnapOutcome> {
    if target_hwnd == 0 {
        return Ok(SnapOutcome::NoTarget);
    }
    let hwnd = HWND(target_hwnd as *mut c_void);
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Ok(SnapOutcome::NoTarget);
    }
    if !is_current_process_elevated() && is_window_elevated(target_hwnd) {
        return Ok(SnapOutcome::AdminBlocked(ADMIN_SNAP_MSG.to_string()));
    }
    if action == SnapAction::Maximize {
        let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
        return Ok(SnapOutcome::Snapped);
    }

    let current_mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let (target_work, snap) = match action {
        SnapAction::NextMonitor | SnapAction::PrevMonitor => {
            let monitors = enumerate_monitors();
            if monitors.len() <= 1 {
                return Ok(SnapOutcome::Snapped);
            }
            let idx = monitors
                .iter()
                .position(|(h, _)| h.0 == current_mon.0)
                .unwrap_or(0);
            let next = if action == SnapAction::NextMonitor {
                (idx + 1) % monitors.len()
            } else {
                (idx + monitors.len() - 1) % monitors.len()
            };
            (monitors[next].1, None)
        }
        _ => (monitor_work_rect(current_mon), Some(action)),
    };
    position_window(hwnd, current_mon, target_work, snap)
}

fn position_window(
    hwnd: HWND,
    current_mon: HMONITOR,
    target_work: Rect,
    snap: Option<SnapAction>,
) -> Result<SnapOutcome> {
    let maximized = unsafe { IsZoomed(hwnd).as_bool() };
    position_with_zoom(
        maximized,
        snap.is_none(),
        |cmd| {
            // SAFETY: Both callers validate the HWND before requesting a move.
            let _ = unsafe { ShowWindow(hwnd, cmd) };
        },
        || {
            let insets = query_frame_insets(hwnd);
            let desired = match snap {
                Some(action) => compute_snap_rect(target_work, action),
                None if maximized => target_work,
                None => {
                    let src_work = monitor_work_rect(current_mon);
                    transfer_rect_to_monitor(
                        query_visible_rect(hwnd).unwrap_or(src_work),
                        src_work,
                        target_work,
                    )
                }
            };
            position_visible_rect(hwnd, desired, insets, snap.is_none() && !maximized)
        },
    )
}

fn position_with_zoom(
    maximized: bool,
    preserve_zoom: bool,
    mut show: impl FnMut(SHOW_WINDOW_CMD),
    position: impl FnOnce() -> windows::core::Result<()>,
) -> Result<SnapOutcome> {
    if maximized {
        show(SW_RESTORE);
    }
    let result = position();
    // Only a successful resize may leave a maximized window restored.
    if maximized && (preserve_zoom || result.is_err()) {
        show(SW_MAXIMIZE);
    }
    match result {
        Ok(()) => Ok(SnapOutcome::Snapped),
        Err(err) if err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) => {
            Ok(SnapOutcome::AdminBlocked(ADMIN_SNAP_MSG.to_string()))
        }
        Err(err) => Err(err.into()),
    }
}

fn transfer_rect_to_monitor(win: Rect, src: Rect, dst: Rect) -> Rect {
    let w = win.width().min(dst.width()).max(200);
    let h = win.height().min(dst.height()).max(150);
    let rel_x = if src.width() > 0 {
        (win.left - src.left) as f64 / src.width() as f64
    } else {
        0.1
    };
    let rel_y = if src.height() > 0 {
        (win.top - src.top) as f64 / src.height() as f64
    } else {
        0.1
    };
    let left = (dst.left + (rel_x * dst.width() as f64).round() as i32)
        .clamp(dst.left, (dst.right - w).max(dst.left));
    let top = (dst.top + (rel_y * dst.height() as f64).round() as i32)
        .clamp(dst.top, (dst.bottom - h).max(dst.top));
    Rect::new(left, top, left + w, top + h)
}

fn query_frame_insets(hwnd: HWND) -> FrameInsets {
    let mut win = RECT::default();
    let mut frame = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut win) }.is_err() {
        return FrameInsets::default();
    }
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if hr.is_err() {
        return FrameInsets::default();
    }
    FrameInsets {
        left: (frame.left - win.left).max(0),
        top: (frame.top - win.top).max(0),
        right: (win.right - frame.right).max(0),
        bottom: (win.bottom - frame.bottom).max(0),
    }
}

fn query_visible_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
        .is_ok()
            || GetWindowRect(hwnd, &mut r).is_ok()
    };
    ok.then_some(Rect::new(r.left, r.top, r.right, r.bottom))
}

fn monitor_work_rect(hmon: HMONITOR) -> Rect {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
        let r = info.rcWork;
        Rect::new(r.left, r.top, r.right, r.bottom)
    } else {
        Rect::new(0, 0, 1920, 1040)
    }
}

fn enumerate_monitors() -> Vec<(HMONITOR, Rect)> {
    let mut list: Vec<(HMONITOR, Rect)> = Vec::new();
    let ptr = (&mut list as *mut Vec<(HMONITOR, Rect)>) as isize;
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(monitor_enum_proc), LPARAM(ptr)) };
    list.sort_by_key(|(_, r)| (r.left, r.top));
    list
}

unsafe extern "system" fn monitor_enum_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<(HMONITOR, Rect)>) };
    list.push((hmon, monitor_work_rect(hmon)));
    BOOL(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_move_failure_restores_zoom() {
        for preserve_zoom in [false, true] {
            let mut commands = Vec::new();
            let result = position_with_zoom(
                true,
                preserve_zoom,
                |cmd| commands.push(cmd),
                || Err(HRESULT::from_win32(ERROR_ACCESS_DENIED.0).into()),
            );
            assert_eq!(commands, [SW_RESTORE, SW_MAXIMIZE]);
            assert!(matches!(result, Ok(SnapOutcome::AdminBlocked(_))));

            commands.clear();
            let result =
                position_with_zoom(true, preserve_zoom, |cmd| commands.push(cmd), || Ok(()));
            assert_eq!(result.unwrap(), SnapOutcome::Snapped);
            assert_eq!(
                commands,
                if preserve_zoom {
                    vec![SW_RESTORE, SW_MAXIMIZE]
                } else {
                    vec![SW_RESTORE]
                }
            );
        }
    }

    const WORK: Rect = Rect::new(0, 0, 1920, 1040);

    #[test]
    fn halves_cover_work_area() {
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::LeftHalf),
            Rect::new(0, 0, 960, 1040)
        );
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::RightHalf),
            Rect::new(960, 0, 1920, 1040)
        );
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::TopHalf),
            Rect::new(0, 0, 1920, 520)
        );
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::BottomHalf),
            Rect::new(0, 520, 1920, 1040)
        );
    }

    #[test]
    fn thirds_and_two_thirds() {
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::FirstThird),
            Rect::new(0, 0, 640, 1040)
        );
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::CenterThird),
            Rect::new(640, 0, 1280, 1040)
        );
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::LastThird),
            Rect::new(1280, 0, 1920, 1040)
        );
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::FirstTwoThirds),
            Rect::new(0, 0, 1280, 1040)
        );
        assert_eq!(
            compute_snap_rect(WORK, SnapAction::LastTwoThirds),
            Rect::new(640, 0, 1920, 1040)
        );
    }

    #[test]
    fn center_70_and_negative_monitor_coords() {
        let c = compute_snap_rect(WORK, SnapAction::Center70);
        assert_eq!(c.width(), (1920.0_f64 * 0.70).round() as i32);
        assert_eq!(c.height(), (1040.0_f64 * 0.70).round() as i32);

        let left_mon = Rect::new(-1920, -100, 0, 980);
        assert_eq!(
            compute_snap_rect(left_mon, SnapAction::RightHalf),
            Rect::new(-960, -100, 0, 980)
        );
    }

    #[test]
    fn dwm_shadow_inset_compensation_100_and_150_dpi() {
        let target = compute_snap_rect(WORK, SnapAction::LeftHalf);
        let adj_100 = compensate_frame_insets(
            target,
            FrameInsets {
                left: 7,
                top: 0,
                right: 7,
                bottom: 7,
            },
        );
        assert_eq!(adj_100, Rect::new(-7, 0, 967, 1047));

        let adj_150 = compensate_frame_insets(
            target,
            FrameInsets {
                left: 11,
                top: 0,
                right: 11,
                bottom: 11,
            },
        );
        assert_eq!(adj_150, Rect::new(-11, 0, 971, 1051));
    }

    #[test]
    fn transfer_rect_to_monitor_preserves_bounds_across_different_monitors() {
        let src = Rect::new(1920, 0, 3840, 1040);
        let dst = Rect::new(0, 0, 1280, 720);
        let win = Rect::new(2120, 100, 3520, 1000); // 1400x900 on larger secondary monitor

        let moved = transfer_rect_to_monitor(win, src, dst);
        assert!(moved.left >= dst.left && moved.right <= dst.right);
        assert!(moved.top >= dst.top && moved.bottom <= dst.bottom);
        assert_eq!(moved.width(), 1280);
        assert_eq!(moved.height(), 720);

        let left_dst = Rect::new(-1920, 0, 0, 1040);
        let small = Rect::new(2220, 150, 3020, 750); // 800x600
        let moved_left = transfer_rect_to_monitor(small, src, left_dst);
        assert!(moved_left.left >= left_dst.left && moved_left.right <= left_dst.right);
        assert_eq!((moved_left.width(), moved_left.height()), (800, 600));
    }
}
