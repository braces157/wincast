use super::{LoopState, PlatformEvent};
use crate::platform::window_host::system_uses_dark_mode;
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW,
    FindWindowExW, GWLP_USERDATA, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_MESSAGE,
    MSGFLT_ALLOW, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PostMessageW, RegisterClassW,
    RegisterWindowMessageW, WM_DESTROY, WM_POWERBROADCAST, WM_SETTINGCHANGE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const EXTERNAL_TRIGGER_DEDUP_WINDOW: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingInstanceAction {
    Show,
    Toggle,
}

pub fn signal_existing_instance(action: ExistingInstanceAction) -> bool {
    let msg_name = match action {
        ExistingInstanceAction::Show => w!("Wincast_Show"),
        ExistingInstanceAction::Toggle => w!("Wincast_Toggle"),
    };
    let msg = unsafe { RegisterWindowMessageW(msg_name) };
    if msg == 0 {
        return false;
    }
    let Ok(hwnd) = (unsafe {
        FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            w!("WincastMessageWindow"),
            PCWSTR::null(),
        )
    }) else {
        return false;
    };
    if hwnd.0.is_null() {
        return false;
    }
    let mut existing_pid: u32 = 0;
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut existing_pid)) };
    if existing_pid != 0 {
        // Grant foreground activation permission from this newly launched foreground
        // process so the existing background instance can reliably focus itself.
        let _ = unsafe { AllowSetForegroundWindow(existing_pid) };
    }
    unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)).is_ok() }
}

pub(super) struct LauncherMessages {
    pub(super) show: u32,
    pub(super) toggle: u32,
}

impl LauncherMessages {
    pub(super) fn register() -> Self {
        Self {
            show: unsafe { RegisterWindowMessageW(w!("Wincast_Show")) },
            toggle: unsafe { RegisterWindowMessageW(w!("Wincast_Toggle")) },
        }
    }

    pub(super) fn event(&self, msg: u32) -> Option<PlatformEvent> {
        // Registration failure returns zero, which is also WM_NULL.
        match msg {
            0 => None,
            m if m == self.show => Some(PlatformEvent::ShowLauncher),
            m if m == self.toggle => Some(PlatformEvent::ToggleLauncher),
            _ => None,
        }
    }
}

pub(super) fn should_accept_external_message(
    last: &mut Option<(u32, Instant)>,
    msg: u32,
    now: Instant,
) -> bool {
    if let Some((prev_msg, prev_at)) = *last
        && prev_msg == msg
        && now.saturating_duration_since(prev_at) < EXTERNAL_TRIGGER_DEDUP_WINDOW
    {
        return false;
    }
    *last = Some((msg, now));
    true
}

pub(super) unsafe fn allow_uipi_launcher_messages(hwnd: HWND, msgs: &LauncherMessages) {
    for msg in [msgs.show, msgs.toggle] {
        if msg != 0 {
            let _ = unsafe { ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None) };
        }
    }
}

pub(super) fn create_broadcast_window(hinstance: Option<HINSTANCE>) -> Option<HWND> {
    let wc = WNDCLASSW {
        lpfnWndProc: Some(broadcast_wnd_proc),
        hInstance: hinstance.unwrap_or_default(),
        lpszClassName: w!("WincastBroadcastWindow"),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    // HWND_MESSAGE windows never receive HWND_BROADCAST, so use a hidden top-level window.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("WincastBroadcastWindow"),
            w!("WincastBroadcast"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )
    }
    .ok()
}

pub(super) fn dispatch_trigger(
    slot: &Cell<Option<(u32, Instant)>>,
    msg: u32,
    now: Instant,
    deliver: impl FnOnce(),
) {
    let mut last = slot.get();
    if !should_accept_external_message(&mut last, msg, now) {
        return;
    }
    slot.set(last);
    deliver();
}

fn dispatch_external_launcher_message(state: &LoopState, msg: u32, event: PlatformEvent) {
    dispatch_trigger(&state.last_external_trigger, msg, Instant::now(), || {
        let _ = unsafe { AllowSetForegroundWindow(GetCurrentProcessId()) };
        (state.on_event)(event);
    });
}

pub(super) unsafe fn handle_shared_message(
    state: &LoopState,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> bool {
    if let Some(event) = state.launcher_messages.event(msg) {
        dispatch_external_launcher_message(state, msg, event);
        return true;
    }
    if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
        if let Some(hook) = state.hotkey_hook.as_ref() {
            hook.reinstall();
        }
        return true;
    }
    if msg == WM_POWERBROADCAST {
        let event = wparam.0 as u32;
        if (event == PBT_APMRESUMEAUTOMATIC || event == PBT_APMRESUMESUSPEND)
            && let Some(hook) = state.hotkey_hook.as_ref()
        {
            hook.reinstall();
        }
        return false;
    }
    if msg != WM_SETTINGCHANGE {
        return false;
    }
    if lparam.0 != 0
        && unsafe { PCWSTR(lparam.0 as *const u16).to_string().ok() }.as_deref()
            == Some("ImmersiveColorSet")
    {
        (state.on_event)(PlatformEvent::ThemeChanged(system_uses_dark_mode()));
    }
    true
}

unsafe extern "system" fn broadcast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const LoopState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*ptr };

    if unsafe { handle_shared_message(state, msg, wparam, lparam) } {
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        state.broadcast_hwnd.set(None);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
