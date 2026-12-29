use super::bindings::Bindings;
use super::{DEFAULT_TOGGLE_HOTKEY_ID, PlatformEvent, WIN_TAP_HOTKEY_ID, WM_APP_HOTKEY_FALLBACK};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WAIT_FAILED, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, LASTINPUTINFO, MOD_ALT, MOD_CONTROL,
    MOD_SHIFT, MOD_WIN, SendInput, VIRTUAL_KEY, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_PACKET, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, MSG,
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW,
    PostMessageW, PostThreadMessageW, QS_ALLINPUT, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const HOTKEY_MODIFIER_MASK: u32 = MOD_ALT.0 | MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_WIN.0;
const HOTKEY_DEDUP_WINDOW: Duration = Duration::from_millis(120);
// Bare Win taps have no native WM_HOTKEY path, so only filter sub-25ms switch bounce
// rather than eating intentional fast Win -> Win open/close double-taps.
const WIN_TAP_BOUNCE_WINDOW: Duration = Duration::from_millis(25);
// Avoid trusting GetAsyncKeyState to prune a Win key that just went down in the hook callback
// (Windows updates async key state after WH_KEYBOARD_LL returns, so simultaneous LWin+RWin
// presses would otherwise erase the first Win key from held_vks).
const WIN_STALE_PRUNE_GRACE: Duration = Duration::from_millis(100);
const HOOK_WATCHDOG_POLL_MS: u32 = 3_000;
const HOOK_SILENT_THRESHOLD_MS: u64 = 5_000;
const HOOK_ACTIVE_INPUT_WINDOW_MS: u64 = 5_000;
const HOOK_WATCHDOG_COOLDOWN_MS: u64 = 10_000;
const HOOK_HOTKEY_STALE_MS: u64 = 500;
const WM_HOOK_SYNC_BINDINGS: u32 = WM_APP + 10;
const WM_HOOK_REINSTALL: u32 = WM_APP + 11;

static LAST_HOOK_EVENT_TICK_MS: AtomicU64 = AtomicU64::new(0);
// Unassigned non-modifier mask key (0xE8) held across synthetic Win-up cancels Windows 11
// Start menu / SearchHost activation even within a single kernel tick, without Ctrl side effects.
pub(super) const WIN_START_MASK_VK: u16 = 0xE8;
pub(super) const WIN_START_MASK_SCAN: u16 = 0;
// Distinct from 0 and MotionWM's MASK_TAG / RELEASE_TAG so hooks ignore only their own injections.
pub(crate) const WINCAST_INJECTED_TAG: usize = 0x5749_4E43;

// Shared between the Win32 message loop thread (native WM_HOTKEY) and the dedicated
// WH_KEYBOARD_LL hook thread (fallback) so both paths honor one 120ms dedup window.
#[derive(Default)]
pub(super) struct SharedHotkeyDedup(Mutex<HashMap<i32, Instant>>);

impl SharedHotkeyDedup {
    pub(super) fn recent(&self, id: i32, now: Instant) -> bool {
        self.recent_within(id, now, HOTKEY_DEDUP_WINDOW)
    }

    pub(super) fn recent_within(&self, id: i32, now: Instant, window: Duration) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .is_some_and(|at| now.saturating_duration_since(*at) < window)
    }

    pub(super) fn record(&self, id: i32, now: Instant) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, now);
    }

    pub(super) fn accept_native(&self, id: i32, now: Instant) -> bool {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if table
            .get(&id)
            .is_some_and(|at| now.saturating_duration_since(*at) < HOTKEY_DEDUP_WINDOW)
        {
            return false;
        }
        table.insert(id, now);
        true
    }
}

#[derive(Default)]
pub(super) struct LowLevelHotkeyState {
    pub(super) hwnd: HWND,
    pub(super) bindings: Bindings,
    pub(super) held_vks: HashSet<u32>,
    pub(super) dedup: Arc<SharedHotkeyDedup>,
    pub(super) win_tap: WinTapState,
}

const WIN_BIT_LEFT: u8 = 1 << 0;
const WIN_BIT_RIGHT: u8 = 1 << 1;

fn win_bit(vk: u32) -> u8 {
    if vk == u32::from(VK_LWIN.0) {
        WIN_BIT_LEFT
    } else if vk == u32::from(VK_RWIN.0) {
        WIN_BIT_RIGHT
    } else {
        0
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WinTapState {
    held_mask: u8,
    dual_win: bool,
    /// True when a non-Win key went DOWN while Win was held (real chord or another hook's
    /// mask injection), which both disarms Windows Start menu and suppresses Wincast toggle.
    chord_down: bool,
    /// True when a key was already held at Win-down (e.g. typing rollover or Ctrl+Win)
    /// or an unexpected mid-hold Win/injected key-up occurred: suppress Wincast toggle
    /// while still masking Start menu on Win-up (releasing a prior key does NOT disarm Start).
    suppress_toggle: bool,
    last_win_down: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WinReleaseOutcome {
    Pass,
    /// Mask Start menu without toggling Wincast (e.g. dual LWin+RWin or typing rollover).
    MaskOnly,
    /// Mask Start menu and toggle Wincast (single uninterrupted bare Win tap).
    MaskAndToggle,
}

impl WinTapState {
    #[cfg(test)]
    pub(super) fn is_idle(self) -> bool {
        self.held_mask == 0
    }

    pub(super) fn is_win_held(self, vk: u32) -> bool {
        let bit = win_bit(vk);
        bit != 0 && (self.held_mask & bit) != 0
    }

    fn note_chord_down(&mut self) {
        if self.held_mask != 0 {
            self.chord_down = true;
        }
    }

    fn press(&mut self, vk: u32, held: &HashSet<u32>, now: Instant) {
        let bit = win_bit(vk);
        if bit == 0 {
            return;
        }
        // Drop any tracked Win key that was already pruned from `held` (e.g. after Win+L lock).
        if (self.held_mask & WIN_BIT_LEFT) != 0 && !held.contains(&u32::from(VK_LWIN.0)) {
            self.held_mask &= !WIN_BIT_LEFT;
        }
        if (self.held_mask & WIN_BIT_RIGHT) != 0 && !held.contains(&u32::from(VK_RWIN.0)) {
            self.held_mask &= !WIN_BIT_RIGHT;
        }
        if self.held_mask == 0 {
            self.dual_win = false;
            self.chord_down = false;
            self.suppress_toggle = false;
        }

        if (self.held_mask & bit) != 0 {
            // Key auto-repeat for an already-held Win key.
            self.last_win_down = Some(now);
            return;
        }
        if self.held_mask != 0 {
            // Second Win key pressed while the other Win key is still down.
            self.held_mask |= bit;
            self.dual_win = true;
            self.last_win_down = Some(now);
            return;
        }
        self.held_mask = bit;
        self.dual_win = false;
        self.chord_down = false;
        // Even if `held` still contains a prior rollover key or a stale Win entry, keep
        // tracking this physical Win hold so Win-up still masks Start menu (MaskOnly).
        self.suppress_toggle = !held.is_empty();
        self.last_win_down = Some(now);
    }

    fn release(&mut self, vk: u32, injected: bool) -> WinReleaseOutcome {
        let bit = win_bit(vk);
        if bit == 0 || (self.held_mask & bit) == 0 {
            // Unrelated key-up (such as typing rollover) does NOT cancel Windows' Start menu,
            // so never set `chord_down`; only suppress toggling on unexpected Win/injected ups.
            if self.held_mask != 0 && (bit != 0 || injected) {
                self.suppress_toggle = true;
            }
            return WinReleaseOutcome::Pass;
        }
        let was_chord_down = self.chord_down;
        let was_suppressed = self.suppress_toggle || self.dual_win;
        self.held_mask &= !bit;
        if self.held_mask == 0 {
            *self = Self::default();
        }
        if injected || was_chord_down {
            WinReleaseOutcome::Pass
        } else if was_suppressed {
            WinReleaseOutcome::MaskOnly
        } else {
            WinReleaseOutcome::MaskAndToggle
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HookAction {
    Pass,
    /// Stale synthetic Win-up from a previous tap arrived after physical Win-down for a new tap;
    /// swallow it so win32k never sees an unmasked Win-down -> synthetic Win-up release.
    SwallowStaleSyntheticWinUp,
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
    // Counts synthetic Win-up events currently in flight from THIS hook thread so a stale
    // double-tap Win-up is swallowed only when it belongs to our own SendInput batch.
    static PENDING_SYNTHETIC_WIN_UPS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

pub(super) struct LowLevelHotkeyHook {
    thread_id: u32,
    join: Option<std::thread::JoinHandle<()>>,
    dedup: Arc<SharedHotkeyDedup>,
    pending_bindings: Arc<Mutex<Option<Bindings>>>,
}

impl LowLevelHotkeyHook {
    pub(super) fn install(hwnd: HWND, bindings: &Bindings) -> Option<Self> {
        let dedup = Arc::new(SharedHotkeyDedup::default());
        let pending_bindings = Arc::new(Mutex::new(Some(bindings.clone())));
        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let th_dedup = Arc::clone(&dedup);
        let th_pending = Arc::clone(&pending_bindings);
        let hwnd_raw = hwnd.0 as isize;
        let join = match std::thread::Builder::new()
            .name("wincast-hotkey-hook".to_string())
            .spawn(move || {
                // SAFETY: The message window is created before the hook and outlives it;
                // the raw handle value is only used to post messages back to that window.
                let hwnd = HWND(hwnd_raw as *mut c_void);
                run_hook_thread(hwnd, th_dedup, th_pending, ready_tx);
            }) {
            Ok(join) => join,
            Err(err) => {
                eprintln!("Low-level hotkey hook thread unavailable: {err}");
                return None;
            }
        };
        match ready_rx.recv() {
            Ok(Some(thread_id)) => Some(Self {
                thread_id,
                join: Some(join),
                dedup,
                pending_bindings,
            }),
            Ok(None) => {
                let _ = join.join();
                None
            }
            Err(err) => {
                let _ = join.join();
                eprintln!("Low-level hotkey hook exited before ready: {err}");
                None
            }
        }
    }

    pub(super) fn sync_bindings(&self, bindings: &Bindings) {
        *self
            .pending_bindings
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(bindings.clone());
        let _ = unsafe {
            PostThreadMessageW(self.thread_id, WM_HOOK_SYNC_BINDINGS, WPARAM(0), LPARAM(0))
        };
    }

    pub(super) fn reinstall(&self) {
        let _ =
            unsafe { PostThreadMessageW(self.thread_id, WM_HOOK_REINSTALL, WPARAM(0), LPARAM(0)) };
    }

    /// If a real `WM_HOTKEY` just fired while `WH_KEYBOARD_LL` saw nothing in the last 500ms,
    /// Windows silently evicted our hook; reinstall it immediately.
    pub(super) fn ensure_alive_after_hotkey(&self) {
        let now_ms = unsafe { GetTickCount64() };
        let last_hook = LAST_HOOK_EVENT_TICK_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last_hook) > HOOK_HOTKEY_STALE_MS {
            self.reinstall();
        }
    }

    pub(super) fn accept_native_hotkey(&self, id: i32, now: Instant) -> bool {
        self.dedup.accept_native(id, now)
    }
}

pub(super) fn should_watchdog_reinstall(
    hook_missing: bool,
    state_idle: bool,
    now_ms: u64,
    last_hook_ms: u64,
    last_reinstall_ms: u64,
    last_input_age_ms: Option<u64>,
) -> bool {
    if hook_missing {
        return true;
    }
    if !state_idle {
        return false;
    }
    if now_ms.saturating_sub(last_reinstall_ms) < HOOK_WATCHDOG_COOLDOWN_MS {
        return false;
    }
    if now_ms.saturating_sub(last_hook_ms) < HOOK_SILENT_THRESHOLD_MS {
        return false;
    }
    last_input_age_ms.is_some_and(|age| age < HOOK_ACTIVE_INPUT_WINDOW_MS)
}

fn last_user_input_age_ms(now_ms: u64) -> Option<u64> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return None;
    }
    // `dwTime` is a 32-bit wrapping tick count; wrap-subtract against the low 32 bits of `now_ms`.
    let now_32 = now_ms as u32;
    Some(u64::from(now_32.wrapping_sub(info.dwTime)))
}

fn hook_state_is_idle() -> bool {
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|guard| {
                guard.as_ref().map(|state| {
                    // Check physical key state rather than trusting tracked sets alone: if
                    // Windows silently evicted the hook mid-keydown, the matching key-up never
                    // arrives and stale entries must not permanently block watchdog recovery.
                    let win_physically_held = ((state.win_tap.held_mask & WIN_BIT_LEFT) != 0
                        && is_key_physically_down(u32::from(VK_LWIN.0)))
                        || ((state.win_tap.held_mask & WIN_BIT_RIGHT) != 0
                            && is_key_physically_down(u32::from(VK_RWIN.0)));
                    let any_held_physically = state
                        .held_vks
                        .iter()
                        .any(|&vk| is_key_physically_down(vk));
                    !win_physically_held && !any_held_physically
                })
            })
            .unwrap_or(false)
    })
}

fn reinstall_ll_hook(hook: &mut HHOOK) {
    if !hook.0.is_null() {
        let _ = unsafe { UnhookWindowsHookEx(*hook) };
    }
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(state) = guard.as_mut()
        {
            state.held_vks.clear();
            state.win_tap = WinTapState::default();
        }
    });
    match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_hotkey_proc), None, 0) } {
        Ok(new_hook) => *hook = new_hook,
        Err(err) => {
            eprintln!("Low-level hotkey fallback reinstall failed: {err}");
            *hook = HHOOK(std::ptr::null_mut());
        }
    }
}

impl Drop for LowLevelHotkeyHook {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(join) = self.join.take()
            && join.thread().id() != std::thread::current().id()
        {
            let _ = join.join();
        }
    }
}

fn run_hook_thread(
    hwnd: HWND,
    dedup: Arc<SharedHotkeyDedup>,
    pending_bindings: Arc<Mutex<Option<Bindings>>>,
    ready_tx: mpsc::Sender<Option<u32>>,
) {
    // Keep this dedicated hook thread above normal CPU priority so load spikes do not
    // push WH_KEYBOARD_LL callbacks past Windows' ~300ms LowLevelHooksTimeout.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }

    // Force creation of this thread's message queue before publishing its id so
    // PostThreadMessageW from the Win32 loop thread cannot race queue creation.
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let thread_id = unsafe { GetCurrentThreadId() };
    let mut last_reinstall_ms = unsafe { GetTickCount64() };
    LAST_HOOK_EVENT_TICK_MS.store(last_reinstall_ms, Ordering::Relaxed);

    let initial = pending_bindings
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        *slot.borrow_mut() = Some(LowLevelHotkeyState {
            hwnd,
            bindings: initial,
            dedup,
            ..Default::default()
        });
    });

    // SAFETY: Installs a process-wide low-level keyboard hook on this dedicated
    // thread, which pumps messages for the lifetime of the hook.
    let mut hook =
        match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_hotkey_proc), None, 0) } {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!("Low-level hotkey fallback unavailable: {err}");
                LOW_LEVEL_HOTKEY_STATE.with(|slot| *slot.borrow_mut() = None);
                let _ = ready_tx.send(None);
                return;
            }
        };
    if ready_tx.send(Some(thread_id)).is_err() {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        LOW_LEVEL_HOTKEY_STATE.with(|slot| *slot.borrow_mut() = None);
        return;
    }

    'hook_loop: loop {
        let wait = unsafe {
            MsgWaitForMultipleObjectsEx(None, HOOK_WATCHDOG_POLL_MS, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if wait == WAIT_FAILED {
            break;
        }
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                break 'hook_loop;
            }
            match msg.message {
                WM_HOOK_SYNC_BINDINGS => {
                    let updated = pending_bindings
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    if let Some(bindings) = updated {
                        LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                            if let Some(state) = slot.borrow_mut().as_mut() {
                                state.bindings = bindings;
                            }
                        });
                    }
                }
                WM_HOOK_REINSTALL => {
                    reinstall_ll_hook(&mut hook);
                    last_reinstall_ms = unsafe { GetTickCount64() };
                }
                _ => {}
            }
        }
        if wait == WAIT_TIMEOUT {
            let now_ms = unsafe { GetTickCount64() };
            let last_hook_ms = LAST_HOOK_EVENT_TICK_MS.load(Ordering::Relaxed);
            if should_watchdog_reinstall(
                hook.0.is_null(),
                hook_state_is_idle(),
                now_ms,
                last_hook_ms,
                last_reinstall_ms,
                last_user_input_age_ms(now_ms),
            ) {
                reinstall_ll_hook(&mut hook);
                last_reinstall_ms = now_ms;
            }
        }
    }

    if !hook.0.is_null() {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
    }
    LOW_LEVEL_HOTKEY_STATE.with(|slot| *slot.borrow_mut() = None);
}

fn modifier_is_down(held_vks: &HashSet<u32>, generic: u16, left: u16, right: u16) -> bool {
    held_vks.contains(&u32::from(generic))
        || held_vks.contains(&u32::from(left))
        || held_vks.contains(&u32::from(right))
}

pub(super) fn is_trackable_vk(vk: u32) -> bool {
    // Reject 0x00 (Windows GetAsyncKeyState(0) permanently returns -32768), VK_PACKET (0xE7,
    // used by IMEs like EVKey for synthetic Unicode input), and >= 0xFF non-key sentinels.
    (1..=0xFE).contains(&vk) && vk != u32::from(VK_PACKET.0)
}

fn is_win_vk(vk: u32) -> bool {
    vk == u32::from(VK_LWIN.0) || vk == u32::from(VK_RWIN.0)
}

fn is_key_physically_down(vk: u32) -> bool {
    is_trackable_vk(vk) && unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

fn win_scan_code(vk: u32) -> u16 {
    if vk == u32::from(VK_LWIN.0) {
        0x5B
    } else if vk == u32::from(VK_RWIN.0) {
        0x5C
    } else {
        vk as u16
    }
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
    [
        key(WIN_START_MASK_VK, WIN_START_MASK_SCAN, KEYBD_EVENT_FLAGS(0)),
        key(
            vk as u16,
            win_scan_code(vk),
            KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
        ),
        key(WIN_START_MASK_VK, WIN_START_MASK_SCAN, KEYEVENTF_KEYUP),
    ]
}

fn send_start_menu_mask(vk: u32) -> bool {
    let inputs = build_start_menu_mask_inputs(vk);
    // SAFETY: `inputs` is a fully initialized keyboard input batch alive for the synchronous call.
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) } as usize;
    if sent == 1 || sent == 2 {
        // Mask key-down went through without its trailing release; release it so 0xE8 never sticks.
        let _ = unsafe { SendInput(&inputs[2..3], size_of::<INPUT>() as i32) };
    }
    sent >= 2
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
    pub(super) fn recent(&self, id: i32, now: Instant) -> bool {
        self.dedup.recent(id, now)
    }

    pub(super) fn record(&self, id: i32, now: Instant) {
        self.dedup.record(id, now);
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
            self.record(id, now);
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
            if !is_down && self.win_tap.is_win_held(vk) {
                return HookAction::SwallowStaleSyntheticWinUp;
            }
            return HookAction::Pass;
        }
        if !is_trackable_vk(vk) {
            return HookAction::Pass;
        }
        if !is_down {
            self.held_vks.remove(&vk);
            return match self.win_tap.release(vk, injected) {
                WinReleaseOutcome::Pass => HookAction::Pass,
                WinReleaseOutcome::MaskOnly => HookAction::BareWinTap {
                    hwnd: self.hwnd,
                    vk,
                    should_deliver: false,
                },
                WinReleaseOutcome::MaskAndToggle => HookAction::BareWinTap {
                    hwnd: self.hwnd,
                    vk,
                    should_deliver: !self
                        .dedup
                        .recent_within(WIN_TAP_HOTKEY_ID, now, WIN_TAP_BOUNCE_WINDOW),
                },
            };
        }
        if !injected && is_win_vk(vk) {
            let within_grace = self
                .win_tap
                .last_win_down
                .is_some_and(|at| now.saturating_duration_since(at) < WIN_STALE_PRUNE_GRACE);
            self.held_vks.retain(|&key| {
                if within_grace && (self.win_tap.held_mask & win_bit(key)) != 0 {
                    return true;
                }
                is_physically_down(key)
            });
            self.win_tap.press(vk, &self.held_vks, now);
        } else {
            self.win_tap.note_chord_down();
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
    if code >= 0 && lparam.0 != 0 {
        LAST_HOOK_EVENT_TICK_MS.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
        // SAFETY: WH_KEYBOARD_LL supplies a KBDLLHOOKSTRUCT for non-negative hook codes.
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let is_up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if (kb.flags.0 & LLKHF_INJECTED.0) != 0 && kb.dwExtraInfo == WINCAST_INJECTED_TAG {
            let own_synthetic_win_up = is_up
                && is_win_vk(kb.vkCode)
                && PENDING_SYNTHETIC_WIN_UPS.with(|pending| {
                    let count = pending.get();
                    if count > 0 {
                        pending.set(count - 1);
                        true
                    } else {
                        false
                    }
                });
            if own_synthetic_win_up {
                let stale = LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                    slot.try_borrow()
                        .ok()
                        .and_then(|guard| guard.as_ref().map(|s| s.win_tap.is_win_held(kb.vkCode)))
                        .unwrap_or(false)
                });
                if stale {
                    return LRESULT(1);
                }
            }
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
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
                HookAction::SwallowStaleSyntheticWinUp => return LRESULT(1),
                HookAction::BareWinTap {
                    hwnd,
                    vk,
                    should_deliver,
                } => {
                    // Send the Start-menu mask and replacement Win-up outside the RefCell borrow
                    // so reentrant hook invocations for our tagged SendInput batch never contend.
                    PENDING_SYNTHETIC_WIN_UPS.with(|pending| {
                        pending.set(pending.get().saturating_add(1));
                    });
                    let masked = send_start_menu_mask(vk);
                    if !masked {
                        PENDING_SYNTHETIC_WIN_UPS.with(|pending| {
                            pending.set(pending.get().saturating_sub(1));
                        });
                    }
                    // Toggle the launcher regardless of mask success: SendInput is blocked when
                    // an elevated (UIPI) window owns focus, but the bare Win tap must still work.
                    if should_deliver {
                        LOW_LEVEL_HOTKEY_STATE.with(|slot| {
                            if let Ok(mut guard) = slot.try_borrow_mut()
                                && let Some(state) = guard.as_mut()
                            {
                                state.record(WIN_TAP_HOTKEY_ID, now);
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
                    // Only swallow the physical Win-up when our replacement Win-up was inserted;
                    // otherwise let it through so Windows never sees a stuck Win key.
                    if masked {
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
