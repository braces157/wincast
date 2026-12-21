use super::bindings::Bindings;
use super::{DEFAULT_TOGGLE_HOTKEY_ID, PlatformEvent, WIN_TAP_HOTKEY_ID, WM_APP_HOTKEY_FALLBACK};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, SendInput,
    VIRTUAL_KEY, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
    VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, PostMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

const HOTKEY_MODIFIER_MASK: u32 = MOD_ALT.0 | MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_WIN.0;
const HOTKEY_DEDUP_WINDOW: Duration = Duration::from_millis(120);
// Unassigned VK used to cancel Windows Start menu activation on bare Win-up
// without triggering application menu bars.
pub(super) const WIN_START_MASK_VK: u16 = 0xE8;
// Distinct from 0 and MotionWM's MASK_TAG / RELEASE_TAG so hooks ignore only their own injections.
pub(super) const WINCAST_INJECTED_TAG: usize = 0x5749_4E43;

#[derive(Default)]
pub(super) struct LowLevelHotkeyState {
    pub(super) hwnd: HWND,
    pub(super) bindings: Bindings,
    pub(super) held_vks: HashSet<u32>,
    pub(super) last_delivery: HashMap<i32, Instant>,
    pub(super) win_tap: WinTapState,
}

#[derive(Default, Clone, Copy)]
pub(super) enum WinTapState {
    #[default]
    Idle,
    Armed(u32),
    Interrupted(u32),
}

impl WinTapState {
    fn key(self) -> Option<u32> {
        match self {
            Self::Idle => None,
            Self::Armed(key) | Self::Interrupted(key) => Some(key),
        }
    }

    fn interrupt(&mut self) {
        if let Self::Armed(key) = *self {
            *self = Self::Interrupted(key);
        }
    }

    fn press(&mut self, vk: u32, held: &HashSet<u32>) {
        match self.key().filter(|key| held.contains(key)) {
            Some(key) if key == vk => {}
            Some(_) => self.interrupt(),
            None if held.contains(&vk) => *self = Self::Idle,
            None if held.is_empty() => *self = Self::Armed(vk),
            None => *self = Self::Interrupted(vk),
        }
    }

    fn release(&mut self, vk: u32) -> bool {
        if self.key() != Some(vk) {
            self.interrupt();
            return false;
        }
        matches!(std::mem::take(self), Self::Armed(_))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HookAction {
    Pass,
    BareWinTap {
        hwnd: HWND,
        vk: u32,
        should_deliver: bool,
    },
    PostFallbacks {
        hwnd: HWND,
        ids: Vec<i32>,
    },
}

thread_local! {
    pub(super) static LOW_LEVEL_HOTKEY_STATE: std::cell::RefCell<Option<LowLevelHotkeyState>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) struct LowLevelHotkeyHook(windows::Win32::UI::WindowsAndMessaging::HHOOK);

impl Drop for LowLevelHotkeyHook {
    fn drop(&mut self) {
        // SAFETY: The hook handle was returned by SetWindowsHookExW on this thread.
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
        LOW_LEVEL_HOTKEY_STATE.with(|slot| *slot.borrow_mut() = None);
    }
}

fn modifier_is_down(held_vks: &HashSet<u32>, generic: u16, left: u16, right: u16) -> bool {
    held_vks.contains(&u32::from(generic))
        || held_vks.contains(&u32::from(left))
        || held_vks.contains(&u32::from(right))
}

fn is_win_vk(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

fn is_key_physically_down(vk: u32) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

pub(super) fn build_start_menu_mask_inputs(vk: u32) -> [INPUT; 3] {
    let key = |w_vk: u16, w_scan: u16, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(w_vk),
                wScan: w_scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: WINCAST_INJECTED_TAG,
            },
        },
    };
    let win_vk = vk as u16;
    [
        key(WIN_START_MASK_VK, 0, KEYBD_EVENT_FLAGS(0)),
        key(WIN_START_MASK_VK, 0, KEYEVENTF_KEYUP),
        key(win_vk, win_vk, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ]
}

fn send_start_menu_mask(vk: u32) -> bool {
    let inputs = build_start_menu_mask_inputs(vk);
    // SAFETY: `inputs` is a fully initialized keyboard input batch alive for the synchronous call.
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) } as usize;
    if sent == 1 {
        // Mask key-down went through without its release; release it so no key remains stuck.
        let _ = unsafe { SendInput(&inputs[1..2], size_of::<INPUT>() as i32) };
    }
    sent == inputs.len()
}

pub(super) fn fallback_modifiers_match(required: u32, flags: u32, held_vks: &HashSet<u32>) -> bool {
    let required = required & HOTKEY_MODIFIER_MASK;
    // Keep modifier state from the same low-level stream as the trigger key. Reading
    // GetAsyncKeyState here races the foreground thread and can report modifiers as
    // up while an elevated window such as Task Manager owns focus.
    let alt_down =
        (flags & LLKHF_ALTDOWN.0) != 0 || modifier_is_down(held_vks, 0x12, VK_LMENU.0, VK_RMENU.0);
    let ctrl_down = modifier_is_down(held_vks, 0x11, VK_LCONTROL.0, VK_RCONTROL.0);
    let shift_down = modifier_is_down(held_vks, 0x10, VK_LSHIFT.0, VK_RSHIFT.0);
    let win_down = modifier_is_down(held_vks, 0x5b, VK_LWIN.0, VK_RWIN.0);
    (required & MOD_ALT.0 != 0) == alt_down
        && (required & MOD_CONTROL.0 != 0) == ctrl_down
        && (required & MOD_SHIFT.0 != 0) == shift_down
        && (required & MOD_WIN.0 != 0) == win_down
}

impl LowLevelHotkeyState {
    fn recent(&self, id: i32, now: Instant) -> bool {
        self.last_delivery
            .get(&id)
            .is_some_and(|at| now.saturating_duration_since(*at) < HOTKEY_DEDUP_WINDOW)
    }

    pub(super) fn match_fallback_hotkeys(
        &mut self,
        vk: u32,
        flags: u32,
        now: Instant,
    ) -> HookAction {
        if !self.held_vks.insert(vk) {
            return HookAction::Pass;
        }

        let mut ids = Vec::new();
        for (&id, &(mods, bound_vk)) in &self.bindings {
            if bound_vk != vk || !fallback_modifiers_match(mods, flags, &self.held_vks) {
                continue;
            }
            if self.recent(id, now) {
                continue;
            }
            self.last_delivery.insert(id, now);
            ids.push(id);
        }

        if ids.is_empty() {
            HookAction::Pass
        } else {
            HookAction::PostFallbacks {
                hwnd: self.hwnd,
                ids,
            }
        }
    }

    pub(super) fn process_key_event(
        &mut self,
        vk: u32,
        flags: u32,
        extra: usize,
        is_down: bool,
        now: Instant,
        is_physically_down: impl Fn(u32) -> bool,
    ) -> HookAction {
        let injected = (flags & LLKHF_INJECTED.0) != 0;
        if injected && extra == WINCAST_INJECTED_TAG {
            return HookAction::Pass;
        }
        if !is_down {
            self.held_vks.remove(&vk);
            if self.win_tap.release(vk) && !injected {
                return HookAction::BareWinTap {
                    hwnd: self.hwnd,
                    vk,
                    should_deliver: !self.recent(WIN_TAP_HOTKEY_ID, now),
                };
            }
            return HookAction::Pass;
        }
        if !injected && is_win_vk(vk) {
            self.held_vks.retain(|&key| is_physically_down(key));
            self.win_tap.press(vk, &self.held_vks);
        } else {
            self.win_tap.interrupt();
        }
        self.match_fallback_hotkeys(vk, flags, now)
    }
}

pub(super) fn event_for_native_hotkey(id: i32) -> PlatformEvent {
    if id == DEFAULT_TOGGLE_HOTKEY_ID {
        PlatformEvent::ToggleLauncher
    } else {
        PlatformEvent::HotkeyTriggered { id }
    }
}

pub(super) fn event_for_fallback_hotkey(id: i32) -> PlatformEvent {
    if id == DEFAULT_TOGGLE_HOTKEY_ID || id == WIN_TAP_HOTKEY_ID {
        PlatformEvent::ToggleLauncher
    } else {
        PlatformEvent::HotkeyTriggered { id }
    }
}

unsafe extern "system" fn low_level_hotkey_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // SAFETY: WH_KEYBOARD_LL supplies a KBDLLHOOKSTRUCT for HC_ACTION callbacks.
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if (kb.flags.0 & LLKHF_INJECTED.0) != 0 && kb.dwExtraInfo == WINCAST_INJECTED_TAG {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
        let msg = wparam.0 as u32;
        let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let is_up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if is_down || is_up {
            let now = Instant::now();
            let action = LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return HookAction::Pass;
                };
                let Some(state) = guard.as_mut() else {
                    return HookAction::Pass;
                };
                state.process_key_event(
                    kb.vkCode,
                    kb.flags.0,
                    kb.dwExtraInfo,
                    is_down,
                    now,
                    is_key_physically_down,
                )
            });

            match action {
                HookAction::Pass => {}
                HookAction::BareWinTap {
                    hwnd,
                    vk,
                    should_deliver,
                } => {
                    // Send the Start-menu mask and replacement Win-up outside the RefCell borrow
                    // so reentrant hook invocations for our tagged SendInput batch never contend.
                    if send_start_menu_mask(vk) {
                        if should_deliver {
                            LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                                if let Ok(mut guard) = slot.try_borrow_mut()
                                    && let Some(state) = guard.as_mut()
                                {
                                    state.last_delivery.insert(WIN_TAP_HOTKEY_ID, now);
                                }
                            });
                            // SAFETY: The message window belongs to this process and is alive while the hook is installed.
                            let _ = unsafe {
                                PostMessageW(
                                    Some(hwnd),
                                    WM_APP_HOTKEY_FALLBACK,
                                    WPARAM(WIN_TAP_HOTKEY_ID as usize),
                                    LPARAM(0),
                                )
                            };
                        }
                        return LRESULT(1);
                    }
                }
                HookAction::PostFallbacks { hwnd, ids } => {
                    for id in ids {
                        // SAFETY: The message window belongs to this process and is alive while the hook is installed.
                        let _ = unsafe {
                            PostMessageW(
                                Some(hwnd),
                                WM_APP_HOTKEY_FALLBACK,
                                WPARAM(id as usize),
                                LPARAM(0),
                            )
                        };
                    }
                }
            }
        }
    }
    // SAFETY: Preserve the system-wide keyboard hook chain.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub(super) fn sync_low_level_hotkey_bindings(bindings: &Bindings) {
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.bindings = bindings.clone();
        }
    });
}

pub(super) fn accept_native_hotkey(id: i32, now: Instant) -> bool {
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return true;
        };
        if state.recent(id, now) {
            return false;
        }
        state.last_delivery.insert(id, now);
        true
    })
}

pub(super) fn install_hook(hwnd: HWND, bindings: &Bindings) -> Option<LowLevelHotkeyHook> {
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        *slot.borrow_mut() = Some(LowLevelHotkeyState {
            hwnd,
            bindings: bindings.clone(),
            ..Default::default()
        });
    });
    // SAFETY: Installs a process-wide low-level keyboard hook on this thread, which pumps
    // messages for the lifetime of the WinCast message loop.
    match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_hotkey_proc), None, 0) } {
        Ok(handle) => Some(LowLevelHotkeyHook(handle)),
        Err(err) => {
            eprintln!("Low-level hotkey fallback unavailable: {err}");
            None
        }
    }
}
