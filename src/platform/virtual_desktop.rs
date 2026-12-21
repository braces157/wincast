use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    IServiceProvider,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_D, VK_F4,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RIGHT, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE, SetForegroundWindow,
    ShowWindow,
};
use windows::core::{GUID, HRESULT, Interface};

use crate::platform::paste::{is_current_process_elevated, is_window_elevated};

const ADMIN_MOVE_MSG: &str = "Cannot move Admin window (target window is elevated)";
const ADJACENT_LEFT: u32 = 3;
const ADJACENT_RIGHT: u32 = 4;
const TYPE_E_OUTOFBOUNDS: HRESULT = HRESULT(0x80028CA1_u32 as i32);

const CLSID_IMMERSIVE_SHELL: GUID = GUID::from_u128(0xC2F03A33_21F5_47FA_B4BB_156362A2F239);
const CLSID_VIRTUAL_DESKTOP_MANAGER_INTERNAL: GUID =
    GUID::from_u128(0xC5E0CDCA_7B6E_41B2_9FC4_D93975CC467B);
const IID_APPLICATION_VIEW_COLLECTION: GUID =
    GUID::from_u128(0x1841C6D7_4F9D_42C0_AF41_8747538F10E5);
/// Windows 11 24H2 / 25H2 / 26H1+ (builds 26100+).
const IID_VDM_INTERNAL_WIN11_24H2: GUID = GUID::from_u128(0x53F5CA0B_158F_4124_900C_057158060B27);
/// Windows 11 23H2 (builds 22631.3085+).
const IID_VDM_INTERNAL_WIN11_23H2: GUID = GUID::from_u128(0xA3175A2D_ED71_4169_B08F_52F5DFB04C59);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAction {
    NextDesktop,
    PrevDesktop,
    NewDesktop,
    CloseDesktop,
    MoveWindowNextDesktop,
    MoveWindowPrevDesktop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopOutcome {
    Done,
    Boundary(String),
    AdminBlocked(String),
    NoTarget,
    Unsupported(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdjacentDesktopError {
    Boundary,
    Com(HRESULT),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VdmLayout {
    Win11_24H2,
    Win11_23H2,
}

impl VdmLayout {
    const fn create_desktop_slot(self) -> usize {
        match self {
            // Slot 10 on Win11 24H2+ is SwitchDesktopAndMoveForegroundView.
            Self::Win11_24H2 => 11,
            Self::Win11_23H2 => 10,
        }
    }

    const fn remove_desktop_slot(self) -> usize {
        match self {
            Self::Win11_24H2 => 13,
            Self::Win11_23H2 => 12,
        }
    }
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        // SAFETY: `CoInitializeEx` safely initializes STA COM on the current thread or returns
        // `RPC_E_CHANGED_MODE` if another apartment is already active.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired 1:1 with a successful `CoInitializeEx` call on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct RawComPtr(NonNull<c_void>);

impl RawComPtr {
    fn from_raw(ptr: *mut c_void) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Reads the function pointer at `slot` in this COM object's vtable.
    ///
    /// # Safety
    /// Caller must ensure `slot` is in bounds for the concrete COM interface behind `self`.
    unsafe fn vtable_fn(&self, slot: usize) -> *const c_void {
        unsafe {
            let vtbl = *(self.0.as_ptr() as *const *const *const c_void);
            *vtbl.add(slot)
        }
    }
}

impl Drop for RawComPtr {
    fn drop(&mut self) {
        // SAFETY: Every COM interface inherits `IUnknown::Release` at vtable slot 2.
        unsafe {
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(self.vtable_fn(2));
            release(self.0.as_ptr());
        }
    }
}

struct ComDesktopSession {
    vdm: RawComPtr,
    layout: VdmLayout,
    view_collection: Option<RawComPtr>,
}

impl ComDesktopSession {
    fn connect() -> Option<Self> {
        // SAFETY: `CLSID_IMMERSIVE_SHELL` implements `IServiceProvider` in explorer.exe.
        let sp: IServiceProvider =
            unsafe { CoCreateInstance(&CLSID_IMMERSIVE_SHELL, None, CLSCTX_ALL) }.ok()?;

        let (vdm, layout) = query_vdm(&sp, &IID_VDM_INTERNAL_WIN11_24H2)
            .map(|p| (p, VdmLayout::Win11_24H2))
            .or_else(|| {
                query_vdm(&sp, &IID_VDM_INTERNAL_WIN11_23H2).map(|p| (p, VdmLayout::Win11_23H2))
            })?;

        let view_collection = query_service_raw(
            &sp,
            &IID_APPLICATION_VIEW_COLLECTION,
            &IID_APPLICATION_VIEW_COLLECTION,
        );

        Some(Self {
            vdm,
            layout,
            view_collection,
        })
    }

    fn get_count(&self) -> Result<u32, HRESULT> {
        let mut count: u32 = 0;
        // SAFETY: Slot 3 is `IVirtualDesktopManagerInternal::GetCount(out u32)` on both layouts.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT =
                std::mem::transmute(self.vdm.vtable_fn(3));
            f(self.vdm.as_ptr(), &mut count)
        };
        if hr.is_ok() { Ok(count) } else { Err(hr) }
    }

    fn move_view_to_desktop(&self, view: &RawComPtr, desktop: &RawComPtr) -> Result<(), HRESULT> {
        // SAFETY: Slot 4 is `MoveViewToDesktop(IApplicationView*, IVirtualDesktop*)`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(self.vdm.vtable_fn(4));
            f(self.vdm.as_ptr(), view.as_ptr(), desktop.as_ptr())
        };
        if hr.is_ok() { Ok(()) } else { Err(hr) }
    }

    fn can_view_move_desktops(&self, view: &RawComPtr) -> Result<bool, HRESULT> {
        let mut can_move: i32 = 0;
        // SAFETY: Slot 5 is `CanViewMoveDesktops(IApplicationView*, out BOOL)`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i32) -> HRESULT =
                std::mem::transmute(self.vdm.vtable_fn(5));
            f(self.vdm.as_ptr(), view.as_ptr(), &mut can_move)
        };
        if hr.is_ok() {
            Ok(can_move != 0)
        } else {
            Err(hr)
        }
    }

    fn get_current_desktop(&self) -> Result<RawComPtr, HRESULT> {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: Slot 6 is `GetCurrentDesktop(out IVirtualDesktop**)`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(self.vdm.vtable_fn(6));
            f(self.vdm.as_ptr(), &mut out)
        };
        if hr.is_ok() {
            RawComPtr::from_raw(out).ok_or(HRESULT(-1))
        } else {
            Err(hr)
        }
    }

    fn get_adjacent_desktop(
        &self,
        from: &RawComPtr,
        direction: u32,
    ) -> Result<RawComPtr, AdjacentDesktopError> {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: Slot 8 is `GetAdjacentDesktop(IVirtualDesktop*, u32, out IVirtualDesktop**)`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                *mut *mut c_void,
            ) -> HRESULT = std::mem::transmute(self.vdm.vtable_fn(8));
            f(self.vdm.as_ptr(), from.as_ptr(), direction, &mut out)
        };
        if hr.is_ok() {
            RawComPtr::from_raw(out).ok_or(AdjacentDesktopError::Com(HRESULT(-1)))
        } else if hr == TYPE_E_OUTOFBOUNDS {
            Err(AdjacentDesktopError::Boundary)
        } else {
            Err(AdjacentDesktopError::Com(hr))
        }
    }

    fn switch_desktop(&self, desktop: &RawComPtr) -> Result<(), HRESULT> {
        // SAFETY: Slot 9 is `SwitchDesktop(IVirtualDesktop*)`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(self.vdm.vtable_fn(9));
            f(self.vdm.as_ptr(), desktop.as_ptr())
        };
        if hr.is_ok() { Ok(()) } else { Err(hr) }
    }

    fn create_desktop(&self) -> Result<RawComPtr, HRESULT> {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: `create_desktop_slot` matches the verified `CreateDesktop` slot for `layout`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(self.vdm.vtable_fn(self.layout.create_desktop_slot()));
            f(self.vdm.as_ptr(), &mut out)
        };
        if hr.is_ok() {
            RawComPtr::from_raw(out).ok_or(HRESULT(-1))
        } else {
            Err(hr)
        }
    }

    fn remove_desktop(&self, desktop: &RawComPtr, fallback: &RawComPtr) -> Result<(), HRESULT> {
        // SAFETY: `remove_desktop_slot` matches the verified `RemoveDesktop` slot for `layout`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT =
                std::mem::transmute(self.vdm.vtable_fn(self.layout.remove_desktop_slot()));
            f(self.vdm.as_ptr(), desktop.as_ptr(), fallback.as_ptr())
        };
        if hr.is_ok() { Ok(()) } else { Err(hr) }
    }

    fn get_view_for_hwnd(&self, hwnd: HWND) -> Result<RawComPtr, HRESULT> {
        let Some(vc) = &self.view_collection else {
            return Err(HRESULT(-1));
        };
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: Slot 6 of `IApplicationViewCollection` is `GetViewForHwnd(HWND, out IApplicationView**)`.
        let hr = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT =
                std::mem::transmute(vc.vtable_fn(6));
            f(vc.as_ptr(), hwnd, &mut out)
        };
        if hr.is_ok() {
            RawComPtr::from_raw(out).ok_or(HRESULT(-1))
        } else {
            Err(hr)
        }
    }
}

fn query_vdm(sp: &IServiceProvider, iid: &GUID) -> Option<RawComPtr> {
    query_service_raw(sp, &CLSID_VIRTUAL_DESKTOP_MANAGER_INTERNAL, iid)
}

fn query_service_raw(sp: &IServiceProvider, service: &GUID, iid: &GUID) -> Option<RawComPtr> {
    let sp_raw = sp.as_raw();
    let mut out: *mut c_void = std::ptr::null_mut();
    // SAFETY: `IServiceProvider::QueryService` is vtable slot 3.
    let hr = unsafe {
        let vtbl = *(sp_raw as *const *const *const c_void);
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(*vtbl.add(3));
        f(sp_raw, service, iid, &mut out)
    };
    if hr.is_ok() {
        RawComPtr::from_raw(out)
    } else {
        None
    }
}

pub fn apply_desktop_action(target_hwnd: isize, action: DesktopAction) -> Result<DesktopOutcome> {
    let _com = ComGuard::init();

    if let Some(session) = ComDesktopSession::connect() {
        return apply_via_com(&session, target_hwnd, action);
    }

    Ok(apply_via_shortcut_fallback(action))
}

fn apply_via_com(
    session: &ComDesktopSession,
    target_hwnd: isize,
    action: DesktopAction,
) -> Result<DesktopOutcome> {
    match action {
        DesktopAction::NextDesktop => {
            switch_adjacent(session, ADJACENT_RIGHT, "Already on the last desktop")
        }
        DesktopAction::PrevDesktop => {
            switch_adjacent(session, ADJACENT_LEFT, "Already on the first desktop")
        }
        DesktopAction::NewDesktop => {
            if let Ok(created) = session.create_desktop() {
                return match session.switch_desktop(&created) {
                    Ok(()) => Ok(DesktopOutcome::Done),
                    Err(_) => Ok(DesktopOutcome::Unsupported(
                        "Could not switch to the new virtual desktop".into(),
                    )),
                };
            }
            Ok(apply_via_shortcut_fallback(action))
        }
        DesktopAction::CloseDesktop => {
            let known_multiple = match session.get_count() {
                Ok(count) if count <= 1 => {
                    return Ok(DesktopOutcome::Boundary(
                        "Cannot close the only virtual desktop".into(),
                    ));
                }
                Ok(_) => true,
                Err(_) => false,
            };
            let Ok(cur) = session.get_current_desktop() else {
                return Ok(apply_via_shortcut_fallback(action));
            };
            let fallback = match session.get_adjacent_desktop(&cur, ADJACENT_LEFT) {
                Ok(desktop) => Ok(desktop),
                Err(left_err) => match session.get_adjacent_desktop(&cur, ADJACENT_RIGHT) {
                    Ok(desktop) => Ok(desktop),
                    Err(right_err) => {
                        if left_err == AdjacentDesktopError::Boundary
                            && right_err == AdjacentDesktopError::Boundary
                        {
                            Err(AdjacentDesktopError::Boundary)
                        } else {
                            Err(AdjacentDesktopError::Com(HRESULT(-1)))
                        }
                    }
                },
            };
            let fallback = match fallback {
                Ok(desktop) => desktop,
                Err(AdjacentDesktopError::Boundary) if !known_multiple => {
                    return Ok(DesktopOutcome::Boundary(
                        "Cannot close the only virtual desktop".into(),
                    ));
                }
                Err(_) => {
                    return Ok(apply_via_shortcut_fallback(action));
                }
            };
            if session.remove_desktop(&cur, &fallback).is_ok() {
                Ok(DesktopOutcome::Done)
            } else {
                Ok(apply_via_shortcut_fallback(action))
            }
        }
        DesktopAction::MoveWindowNextDesktop => move_window_adjacent(
            session,
            target_hwnd,
            ADJACENT_RIGHT,
            "Already on the last desktop",
        ),
        DesktopAction::MoveWindowPrevDesktop => move_window_adjacent(
            session,
            target_hwnd,
            ADJACENT_LEFT,
            "Already on the first desktop",
        ),
    }
}

fn adjacent_direction_action(direction: u32) -> DesktopAction {
    if direction == ADJACENT_RIGHT {
        DesktopAction::NextDesktop
    } else {
        DesktopAction::PrevDesktop
    }
}

fn switch_adjacent(
    session: &ComDesktopSession,
    direction: u32,
    boundary_msg: &str,
) -> Result<DesktopOutcome> {
    let fallback_action = adjacent_direction_action(direction);
    let Ok(cur) = session.get_current_desktop() else {
        return Ok(apply_via_shortcut_fallback(fallback_action));
    };
    let target = match session.get_adjacent_desktop(&cur, direction) {
        Ok(target) => target,
        Err(AdjacentDesktopError::Boundary) => {
            return Ok(DesktopOutcome::Boundary(boundary_msg.into()));
        }
        Err(AdjacentDesktopError::Com(_)) => {
            return Ok(apply_via_shortcut_fallback(fallback_action));
        }
    };
    if session.switch_desktop(&target).is_ok() {
        Ok(DesktopOutcome::Done)
    } else {
        Ok(apply_via_shortcut_fallback(fallback_action))
    }
}

fn move_window_adjacent(
    session: &ComDesktopSession,
    target_hwnd: isize,
    direction: u32,
    boundary_msg: &str,
) -> Result<DesktopOutcome> {
    let Some(root_hwnd) = validate_movable_hwnd(target_hwnd) else {
        return Ok(DesktopOutcome::NoTarget);
    };
    if !is_current_process_elevated() && is_window_elevated(root_hwnd.0 as isize) {
        return Ok(DesktopOutcome::AdminBlocked(ADMIN_MOVE_MSG.to_string()));
    }

    let Ok(cur) = session.get_current_desktop() else {
        return Ok(DesktopOutcome::Unsupported(
            "Virtual Desktop COM service unavailable".into(),
        ));
    };
    let target = match session.get_adjacent_desktop(&cur, direction) {
        Ok(target) => target,
        Err(AdjacentDesktopError::Boundary) => {
            return Ok(DesktopOutcome::Boundary(boundary_msg.into()));
        }
        Err(AdjacentDesktopError::Com(_)) => {
            return Ok(DesktopOutcome::Unsupported(
                "Virtual Desktop COM service unavailable".into(),
            ));
        }
    };

    let Ok(view) = session.get_view_for_hwnd(root_hwnd) else {
        return Ok(DesktopOutcome::NoTarget);
    };
    if matches!(session.can_view_move_desktops(&view), Ok(false)) {
        return Ok(DesktopOutcome::Unsupported(
            "Active window cannot be moved between desktops".into(),
        ));
    }

    match session.move_view_to_desktop(&view, &target) {
        Ok(()) => {
            if session.switch_desktop(&target).is_ok() {
                focus_moved_window(root_hwnd);
                Ok(DesktopOutcome::Done)
            } else {
                let outcome = apply_via_shortcut_fallback(adjacent_direction_action(direction));
                if outcome == DesktopOutcome::Done {
                    focus_moved_window(root_hwnd);
                }
                Ok(outcome)
            }
        }
        Err(hr) if hr == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) => {
            Ok(DesktopOutcome::AdminBlocked(ADMIN_MOVE_MSG.to_string()))
        }
        Err(_) => Ok(DesktopOutcome::Unsupported(
            "Could not move window to the adjacent desktop".into(),
        )),
    }
}

fn validate_movable_hwnd(target_hwnd: isize) -> Option<HWND> {
    if target_hwnd == 0 {
        return None;
    }
    let raw = HWND(target_hwnd as *mut c_void);
    // SAFETY: `IsWindow`, `GetAncestor`, and `IsWindowVisible` safely handle any HWND.
    unsafe {
        if !IsWindow(Some(raw)).as_bool() {
            return None;
        }
        let root = GetAncestor(raw, GA_ROOT);
        let hwnd = if root.0.is_null() { raw } else { root };
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        if is_window_cloaked(hwnd) {
            return None;
        }
        Some(hwnd)
    }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: `DwmGetWindowAttribute` writes a single `u32` into `&mut cloaked`.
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

fn focus_moved_window(hwnd: HWND) {
    // SAFETY: `hwnd` was validated as a live top-level window before moving.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

fn apply_via_shortcut_fallback(action: DesktopAction) -> DesktopOutcome {
    send_shortcut(
        action,
        Duration::from_millis(120),
        any_modifier_down,
        |inputs| {
            // SAFETY: The slice contains initialized keyboard events.
            unsafe { SendInput(inputs, size_of::<INPUT>() as i32) }
        },
    )
}

fn send_shortcut(
    action: DesktopAction,
    timeout: Duration,
    mut modifier_down: impl FnMut() -> bool,
    mut send: impl FnMut(&[INPUT]) -> u32,
) -> DesktopOutcome {
    let Some((vk, extended)) = fallback_chord_key(action) else {
        return DesktopOutcome::Unsupported(
            "Moving windows across virtual desktops requires a supported Windows 11 build".into(),
        );
    };

    let deadline = Instant::now() + timeout;
    while modifier_down() {
        if Instant::now() >= deadline {
            return DesktopOutcome::Unsupported(
                "Release modifier keys and try the virtual desktop command again".into(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let inputs = build_ctrl_win_shortcut_inputs(vk, extended);
    let sent = send(&inputs);
    if sent != inputs.len() as u32 {
        let cleanup = build_shortcut_cleanup_inputs(vk, extended);
        send(&cleanup);
        return DesktopOutcome::Unsupported(format!(
            "Could not send virtual desktop shortcut ({sent}/{} inputs)",
            inputs.len()
        ));
    }
    DesktopOutcome::Done
}

fn fallback_chord_key(action: DesktopAction) -> Option<(VIRTUAL_KEY, bool)> {
    match action {
        DesktopAction::NextDesktop => Some((VK_RIGHT, true)),
        DesktopAction::PrevDesktop => Some((VK_LEFT, true)),
        DesktopAction::NewDesktop => Some((VK_D, false)),
        DesktopAction::CloseDesktop => Some((VK_F4, false)),
        DesktopAction::MoveWindowNextDesktop | DesktopAction::MoveWindowPrevDesktop => None,
    }
}

fn any_modifier_down() -> bool {
    [
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LWIN,
        VK_RWIN,
    ]
    .iter()
    .any(|vk| (unsafe { GetAsyncKeyState(i32::from(vk.0)) } as u16 & 0x8000) != 0)
}

fn make_key_input(key: VIRTUAL_KEY, extended: bool, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn build_ctrl_win_shortcut_inputs(vk: VIRTUAL_KEY, extended: bool) -> [INPUT; 6] {
    [
        make_key_input(VK_LCONTROL, false, false),
        make_key_input(VK_LWIN, true, false),
        make_key_input(vk, extended, false),
        make_key_input(vk, extended, true),
        make_key_input(VK_LWIN, true, true),
        make_key_input(VK_LCONTROL, false, true),
    ]
}

fn build_shortcut_cleanup_inputs(vk: VIRTUAL_KEY, extended: bool) -> [INPUT; 3] {
    [
        make_key_input(vk, extended, true),
        make_key_input(VK_LWIN, true, true),
        make_key_input(VK_LCONTROL, false, true),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_modifier_timeout_sends_no_shortcut_or_cleanup() {
        let result = send_shortcut(
            DesktopAction::CloseDesktop,
            Duration::ZERO,
            || true,
            |_| panic!("held modifier must prevent input injection"),
        );
        assert!(matches!(result, DesktopOutcome::Unsupported(_)));
    }

    #[test]
    fn vdm_layout_slots_match_win11_23h2_and_24h2_contracts() {
        assert_eq!(VdmLayout::Win11_24H2.create_desktop_slot(), 11);
        assert_eq!(VdmLayout::Win11_24H2.remove_desktop_slot(), 13);
        assert_eq!(VdmLayout::Win11_23H2.create_desktop_slot(), 10);
        assert_eq!(VdmLayout::Win11_23H2.remove_desktop_slot(), 12);
    }

    #[test]
    fn fallback_chord_maps_desktop_actions_correctly() {
        assert_eq!(
            fallback_chord_key(DesktopAction::NextDesktop),
            Some((VK_RIGHT, true))
        );
        assert_eq!(
            fallback_chord_key(DesktopAction::PrevDesktop),
            Some((VK_LEFT, true))
        );
        assert_eq!(
            fallback_chord_key(DesktopAction::NewDesktop),
            Some((VK_D, false))
        );
        assert_eq!(
            fallback_chord_key(DesktopAction::CloseDesktop),
            Some((VK_F4, false))
        );
        assert_eq!(
            fallback_chord_key(DesktopAction::MoveWindowNextDesktop),
            None
        );
        assert_eq!(
            fallback_chord_key(DesktopAction::MoveWindowPrevDesktop),
            None
        );
    }

    #[test]
    fn shortcut_inputs_wrap_ctrl_win_and_release_in_reverse_order() {
        let seq = build_ctrl_win_shortcut_inputs(VK_RIGHT, true);
        let vks: Vec<VIRTUAL_KEY> = seq.iter().map(|i| unsafe { i.Anonymous.ki.wVk }).collect();
        assert_eq!(
            vks,
            vec![
                VK_LCONTROL,
                VK_LWIN,
                VK_RIGHT,
                VK_RIGHT,
                VK_LWIN,
                VK_LCONTROL
            ]
        );

        let flags: Vec<KEYBD_EVENT_FLAGS> = seq
            .iter()
            .map(|i| unsafe { i.Anonymous.ki.dwFlags })
            .collect();
        assert!(!flags[0].contains(KEYEVENTF_KEYUP));
        assert!(flags[1].contains(KEYEVENTF_EXTENDEDKEY) && !flags[1].contains(KEYEVENTF_KEYUP));
        assert!(flags[2].contains(KEYEVENTF_EXTENDEDKEY) && !flags[2].contains(KEYEVENTF_KEYUP));
        assert!(flags[3].contains(KEYEVENTF_EXTENDEDKEY) && flags[3].contains(KEYEVENTF_KEYUP));
        assert!(flags[4].contains(KEYEVENTF_EXTENDEDKEY) && flags[4].contains(KEYEVENTF_KEYUP));
        assert!(flags[5].contains(KEYEVENTF_KEYUP));
    }

    #[test]
    fn zero_hwnd_is_rejected_as_no_target() {
        assert!(validate_movable_hwnd(0).is_none());
    }
}
