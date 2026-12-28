use super::clipboard::{CLIPBOARD_TIMER_ID, MonitorMode};
use super::hotkeys::LowLevelHotkeyHook;
use super::{DEFAULT_TOGGLE_HOTKEY_ID, LoopCommand, LoopState, PlatformEvent};
use std::collections::{HashMap, VecDeque};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::KillTimer;

// Owned only by the outer pump. Nested window messages cannot mutate registrations.
type Binding = (u32, u32);
pub(super) type Bindings = HashMap<i32, Binding>;

pub(super) fn replace_hotkey(
    previous: Option<Binding>,
    requested: Binding,
    unregister: impl FnOnce(),
    mut register: impl FnMut(Binding) -> bool,
) -> Option<Binding> {
    if previous == Some(requested) {
        return previous;
    }
    if previous.is_some() {
        unregister();
    }
    if register(requested) {
        Some(requested)
    } else {
        previous.filter(|&binding| register(binding))
    }
}

pub(super) fn register_binding(
    hwnd: HWND,
    bindings: &mut Bindings,
    id: i32,
    requested: Binding,
) -> bool {
    let active = replace_hotkey(
        bindings.get(&id).copied(),
        requested,
        || {
            let _ = unsafe { UnregisterHotKey(Some(hwnd), id) };
        },
        |(mods, key)| {
            unsafe { RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(mods), key) }.is_ok()
        },
    );
    if let Some(binding) = active {
        bindings.insert(id, binding);
    } else {
        bindings.remove(&id);
    }
    active == Some(requested)
}

pub(super) fn handle_commands(
    hwnd: HWND,
    state: &LoopState,
    bindings: &mut Bindings,
    hook: Option<&LowLevelHotkeyHook>,
    pending: VecDeque<LoopCommand>,
) {
    for cmd in pending {
        match cmd {
            LoopCommand::RegisterHotkey { id, modifiers, vk } => {
                if !register_binding(hwnd, bindings, id, (modifiers, vk)) {
                    (state.on_event)(PlatformEvent::HotkeyError(format!(
                        "Could not register hotkey #{id} (already in use)"
                    )));
                }
            }
            LoopCommand::UnregisterHotkey { id } => {
                let _ = unsafe { UnregisterHotKey(Some(hwnd), id) };
                bindings.remove(&id);
            }
            LoopCommand::UpdateToggleHotkey {
                modifiers,
                vk,
                label,
            } => {
                let requested = (modifiers | MOD_NOREPEAT.0, vk);
                if !register_binding(hwnd, bindings, DEFAULT_TOGGLE_HOTKEY_ID, requested) {
                    (state.on_event)(PlatformEvent::HotkeyError(format!(
                        "Could not register {label} (already in use by another app)"
                    )));
                }
            }
            LoopCommand::SetClipboardPaused(paused) => {
                let mut monitor = state.monitor.get();
                monitor.mode = if paused {
                    MonitorMode::Paused
                } else {
                    MonitorMode::Idle
                };
                state.monitor.set(monitor);
                if paused {
                    state.image_encoder.cancel();
                    let _ = unsafe { KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID) };
                }
            }
            LoopCommand::Shutdown => return,
        }
    }
    if let Some(hook) = hook {
        hook.sync_bindings(bindings);
    }
}
