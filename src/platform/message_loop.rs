use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsString, c_void};
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, WM_QUIT,
};
use windows::core::HRESULT;

use anyhow::{Result, anyhow};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{CloseHandle, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, RegisterHotKey, SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SPACE,
};
use windows::Win32::UI::Shell::DROPFILES;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CallNextHookEx, ChangeWindowMessageFilterEx, CreateWindowExW,
    DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowExW, GWLP_USERDATA,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HC_ACTION, HWND_MESSAGE,
    KBDLLHOOKSTRUCT, KillTimer, LLKHF_ALTDOWN, LLKHF_INJECTED, MSG, MSGFLT_ALLOW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetTimer, SetWindowLongPtrW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY, WM_HOTKEY, WM_KEYDOWN, WM_KEYUP,
    WM_SETTINGCHANGE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::platform::icons::dib_to_png;
use crate::platform::window_host::system_uses_dark_mode;

pub const DEFAULT_TOGGLE_HOTKEY_ID: i32 = 1;
pub const WIN_TAP_HOTKEY_ID: i32 = 2;
const WM_APP_HOTKEY_FALLBACK: u32 = WM_APP + 2;
const CLIPBOARD_TIMER_ID: usize = 1;
const CLIPBOARD_DEBOUNCE_MS: u32 = 80;
const EXTERNAL_TRIGGER_DEDUP_WINDOW: Duration = Duration::from_millis(50);
const MAX_CLIPBOARD_RETRIES: u8 = 2;
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_CLIPBOARD_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_CLIPBOARD_FILES_BYTES: usize = 2 * 1024 * 1024;
const CP_ACP: u32 = 0;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: i32,
        lp_wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;
}

static MESSAGE_WINDOW_HWND: AtomicIsize = AtomicIsize::new(0);

const HOTKEY_MODIFIER_MASK: u32 = MOD_ALT.0 | MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_WIN.0;
const HOTKEY_DEDUP_WINDOW: Duration = Duration::from_millis(120);
// Unassigned VK used to cancel Windows Start menu activation on bare Win-up
// without triggering application menu bars.
const WIN_START_MASK_VK: u16 = 0xE8;
// Distinct from 0 and MotionWM's MASK_TAG / RELEASE_TAG so hooks ignore only their own injections.
const WINCAST_INJECTED_TAG: usize = 0x5749_4E43;

#[derive(Default)]
struct LowLevelHotkeyState {
    hwnd: HWND,
    bindings: HashMap<i32, (u32, u32)>,
    held_vks: HashSet<u32>,
    last_delivery: HashMap<i32, Instant>,
    win_tap: Option<WinTapState>,
}

struct WinTapState {
    vk: u32,
    interrupted: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum HookAction {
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
    static LOW_LEVEL_HOTKEY_STATE: std::cell::RefCell<Option<LowLevelHotkeyState>> =
        const { std::cell::RefCell::new(None) };
}

struct LowLevelHotkeyHook(windows::Win32::UI::WindowsAndMessaging::HHOOK);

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

fn build_start_menu_mask_inputs(vk: u32) -> [INPUT; 3] {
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

fn fallback_modifiers_match(required: u32, flags: u32, held_vks: &HashSet<u32>) -> bool {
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
    fn match_fallback_hotkeys(&mut self, vk: u32, flags: u32, now: Instant) -> HookAction {
        if !self.held_vks.insert(vk) {
            return HookAction::Pass;
        }

        let mut ids = Vec::new();
        for (&id, &(mods, bound_vk)) in &self.bindings {
            if bound_vk != vk || !fallback_modifiers_match(mods, flags, &self.held_vks) {
                continue;
            }
            let recent = self
                .last_delivery
                .get(&id)
                .is_some_and(|at| now.saturating_duration_since(*at) < HOTKEY_DEDUP_WINDOW);
            if recent {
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

    fn process_key_event(
        &mut self,
        vk: u32,
        flags: u32,
        extra: usize,
        is_down: bool,
        now: Instant,
        is_physically_down: impl Fn(u32) -> bool,
    ) -> HookAction {
        let injected = (flags & LLKHF_INJECTED.0) != 0;
        if injected {
            if extra == WINCAST_INJECTED_TAG {
                return HookAction::Pass;
            }
            if !is_down {
                self.held_vks.remove(&vk);
                if is_win_vk(vk) && self.win_tap.as_ref().is_some_and(|tap| tap.vk == vk) {
                    self.win_tap = None;
                } else if let Some(tap) = self.win_tap.as_mut() {
                    tap.interrupted = true;
                }
                return HookAction::Pass;
            }
            if let Some(tap) = self.win_tap.as_mut() {
                tap.interrupted = true;
            }
            return self.match_fallback_hotkeys(vk, flags, now);
        }

        if !is_down {
            self.held_vks.remove(&vk);
            if is_win_vk(vk) {
                if self.win_tap.as_ref().is_some_and(|tap| tap.vk == vk) {
                    let tap = self.win_tap.take().expect("win tap state was checked");
                    if !tap.interrupted {
                        let recent = self
                            .last_delivery
                            .get(&WIN_TAP_HOTKEY_ID)
                            .is_some_and(|at| {
                                now.saturating_duration_since(*at) < HOTKEY_DEDUP_WINDOW
                            });
                        return HookAction::BareWinTap {
                            hwnd: self.hwnd,
                            vk: tap.vk,
                            should_deliver: !recent,
                        };
                    }
                } else if let Some(tap) = self.win_tap.as_mut() {
                    tap.interrupted = true;
                }
            } else if let Some(tap) = self.win_tap.as_mut() {
                tap.interrupted = true;
            }
            return HookAction::Pass;
        }

        if is_win_vk(vk) {
            self.held_vks.retain(|&held_vk| is_physically_down(held_vk));
            if self
                .win_tap
                .as_ref()
                .is_some_and(|tap| !self.held_vks.contains(&tap.vk))
            {
                self.win_tap = None;
            }
            if let Some(tap) = self.win_tap.as_mut() {
                if tap.vk != vk {
                    tap.interrupted = true;
                }
            } else if !self.held_vks.contains(&vk) {
                let other_held = self.held_vks.iter().any(|&held_vk| held_vk != vk);
                self.win_tap = Some(WinTapState {
                    vk,
                    interrupted: other_held,
                });
            }
        } else if let Some(tap) = self.win_tap.as_mut() {
            tap.interrupted = true;
        }

        self.match_fallback_hotkeys(vk, flags, now)
    }
}

fn event_for_native_hotkey(id: i32) -> PlatformEvent {
    if id == DEFAULT_TOGGLE_HOTKEY_ID {
        PlatformEvent::ToggleLauncher
    } else {
        PlatformEvent::HotkeyTriggered { id }
    }
}

fn event_for_fallback_hotkey(id: i32) -> PlatformEvent {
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

fn sync_low_level_hotkey_bindings(bindings: &HashMap<i32, (u32, u32)>) {
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.bindings = bindings.clone();
        }
    });
}

fn accept_native_hotkey(id: i32, now: Instant) -> bool {
    LOW_LEVEL_HOTKEY_STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return true;
        };
        if state
            .last_delivery
            .get(&id)
            .is_some_and(|at| now.saturating_duration_since(*at) < HOTKEY_DEDUP_WINDOW)
        {
            return false;
        }
        state.last_delivery.insert(id, now);
        true
    })
}

pub fn clipboard_owner_hwnd() -> Option<HWND> {
    let raw = MESSAGE_WINDOW_HWND.load(Ordering::SeqCst);
    (raw != 0).then_some(HWND(raw as *mut c_void))
}

#[derive(Debug, Clone)]
pub enum PlatformEvent {
    ToggleLauncher,
    ShowLauncher,
    HotkeyTriggered {
        id: i32,
    },
    HotkeyError(String),
    ClipboardText {
        hash: String,
        text: String,
        source_app: Option<String>,
    },
    ClipboardImage {
        hash: String,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        source_app: Option<String>,
    },
    ClipboardFiles {
        hash: String,
        paths: Vec<PathBuf>,
        source_app: Option<String>,
    },
    TrayOpen,
    TraySettings,
    TrayQuit,
    ThemeChanged(bool),
}

#[derive(Debug, Clone)]
pub enum LoopCommand {
    RegisterHotkey {
        id: i32,
        modifiers: u32,
        vk: u32,
    },
    UnregisterHotkey {
        id: i32,
    },
    UpdateToggleHotkey {
        modifiers: u32,
        vk: u32,
        label: String,
    },
    SetClipboardPaused(bool),
    Shutdown,
}

#[derive(Default)]
struct Commands {
    pending: Mutex<VecDeque<LoopCommand>>,
    stopped: AtomicBool,
}

impl Commands {
    fn push(&self, cmd: LoopCommand) {
        // Stopping never depends on acquiring or draining the command queue.
        if matches!(cmd, LoopCommand::Shutdown) {
            self.stopped.store(true, Ordering::Release);
        } else if !self.stopped.load(Ordering::Acquire) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(cmd);
        }
    }

    fn take(&self) -> VecDeque<LoopCommand> {
        std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub struct MessageLoopHandle {
    commands: Arc<Commands>,
    wake: Arc<OwnedHandle>,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn wake_loop(wake: &OwnedHandle) {
    if let Err(err) = unsafe { SetEvent(HANDLE(wake.as_raw_handle())) } {
        eprintln!("Win32 wake failed, relying on bounded wait: {err}");
    }
}

impl MessageLoopHandle {
    pub fn start(on_event: impl Fn(PlatformEvent) + Send + Sync + 'static) -> Result<Self> {
        let on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync> = Arc::new(on_event);
        let commands = Arc::new(Commands::default());
        // Auto-reset events coalesce sends without consuming Win32 message queue slots.
        let event = unsafe { CreateEventW(None, false, false, None)? };
        // SAFETY: CreateEventW returned a fresh handle and transfers ownership to us.
        let wake = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
        let image_encoder = ImageEncoder::spawn(Arc::clone(&wake))?;
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize>>();
        let th_commands = Arc::clone(&commands);
        let th_wake = Arc::clone(&wake);
        let join = std::thread::Builder::new()
            .name("wincast-win32-loop".to_string())
            .spawn(move || run_loop(on_event, th_commands, th_wake, image_encoder, ready_tx))?;

        match ready_rx.recv() {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                let _ = join.join();
                return Err(err);
            }
            Err(err) => {
                let _ = join.join();
                return Err(anyhow!("Win32 loop exited before ready: {err}"));
            }
        }
        Ok(Self {
            commands,
            wake,
            join: Mutex::new(Some(join)),
        })
    }

    pub fn send(&self, cmd: LoopCommand) {
        self.commands.push(cmd);
        wake_loop(&self.wake);
    }

    pub fn shutdown(&self) {
        self.send(LoopCommand::Shutdown);
        let join = self.join.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(join) = join
            && join.thread().id() != std::thread::current().id()
        {
            let _ = join.join();
        }
    }
}

impl Drop for MessageLoopHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingInstanceAction {
    Show,
    Toggle,
}

pub fn notify_existing_instance() -> bool {
    signal_existing_instance(ExistingInstanceAction::Show)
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

struct ClipFormats {
    exclude_monitor: u32,
    viewer_ignore: u32,
    wincast_ignore: u32,
    can_include_history: u32,
    png: u32,
}

impl ClipFormats {
    fn register() -> Self {
        unsafe {
            Self {
                exclude_monitor: RegisterClipboardFormatW(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )),
                viewer_ignore: RegisterClipboardFormatW(w!("ClipboardViewerIgnore")),
                wincast_ignore: RegisterClipboardFormatW(w!("WincastIgnore")),
                can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                png: RegisterClipboardFormatW(w!("PNG")),
            }
        }
    }
}

struct LauncherMessages {
    show: u32,
    toggle: u32,
}

impl LauncherMessages {
    fn register() -> Self {
        Self {
            show: unsafe { RegisterWindowMessageW(w!("Wincast_Show")) },
            toggle: unsafe { RegisterWindowMessageW(w!("Wincast_Toggle")) },
        }
    }

    fn event(&self, msg: u32) -> Option<PlatformEvent> {
        // Registration failure returns zero, which is also WM_NULL.
        match msg {
            0 => None,
            m if m == self.show => Some(PlatformEvent::ShowLauncher),
            m if m == self.toggle => Some(PlatformEvent::ToggleLauncher),
            _ => None,
        }
    }
}

enum ClipboardImageJob {
    Png {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
    Dib {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
}

#[derive(Default)]
struct ImageEncodeQueue {
    pending: Option<(u32, ClipboardImageJob)>,
    completed: Option<PlatformEvent>,
    latest_seq: u32,
    next_seq: u32,
    shutdown: bool,
}

struct ImageEncoder {
    queue: Arc<(Mutex<ImageEncodeQueue>, Condvar)>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl ImageEncoder {
    fn spawn(wake: Arc<OwnedHandle>) -> Result<Self> {
        let queue = Arc::new((Mutex::new(ImageEncodeQueue::default()), Condvar::new()));
        let thread_queue = Arc::clone(&queue);
        let join = std::thread::Builder::new()
            .name("wincast-clip-image".into())
            .spawn(move || run_image_encoder(thread_queue, wake))?;
        Ok(Self {
            queue,
            join: Some(join),
        })
    }

    fn submit(&self, job: ClipboardImageJob) {
        let (lock, cvar) = &*self.queue;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        if queue.shutdown {
            return;
        }
        queue.next_seq = queue.next_seq.wrapping_add(1);
        if queue.next_seq == 0 {
            queue.next_seq = 1;
        }
        let seq = queue.next_seq;
        queue.latest_seq = seq;
        queue.completed = None;
        queue.pending = Some((seq, job));
        drop(queue);
        cvar.notify_one();
    }

    fn cancel(&self) {
        let mut queue = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        queue.latest_seq = 0;
        queue.pending = None;
        queue.completed = None;
    }

    fn take_completed(&self) -> Option<PlatformEvent> {
        self.queue
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .completed
            .take()
    }

    fn shutdown(&mut self) {
        let (lock, cvar) = &*self.queue;
        {
            let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
            queue.shutdown = true;
            queue.completed = None;
            queue.pending = None;
        }
        cvar.notify_all();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for ImageEncoder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_image_encoder(queue: Arc<(Mutex<ImageEncodeQueue>, Condvar)>, wake: Arc<OwnedHandle>) {
    let (lock, cvar) = &*queue;
    loop {
        let (seq, job) = {
            let mut queue_guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if queue_guard.shutdown {
                    return;
                }
                if let Some(job) = queue_guard.pending.take() {
                    break job;
                }
                queue_guard = cvar.wait(queue_guard).unwrap_or_else(|e| e.into_inner());
            }
        };
        if !image_job_is_current(&queue, seq) {
            continue;
        }
        let Some(event) = encode_clipboard_image(job) else {
            continue;
        };
        if complete_image(&queue, seq, event) {
            wake_loop(&wake);
        }
    }
}

fn complete_image(
    queue: &Arc<(Mutex<ImageEncodeQueue>, Condvar)>,
    seq: u32,
    event: PlatformEvent,
) -> bool {
    let mut queue = queue.0.lock().unwrap_or_else(|e| e.into_inner());
    if queue.shutdown || queue.latest_seq != seq {
        return false;
    }
    queue.completed = Some(event);
    true
}

fn image_job_is_current(queue: &Arc<(Mutex<ImageEncodeQueue>, Condvar)>, seq: u32) -> bool {
    let (lock, _) = &**queue;
    let queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    !queue.shutdown && queue.latest_seq == seq
}

fn encode_clipboard_image(job: ClipboardImageJob) -> Option<PlatformEvent> {
    match job {
        ClipboardImageJob::Png { bytes, source_app } => {
            let (width, height) = probe_png_dimensions(&bytes)?;
            let hash = blake3::hash(&bytes).to_hex().to_string();
            Some(PlatformEvent::ClipboardImage {
                hash,
                png_bytes: bytes,
                width,
                height,
                source_app,
            })
        }
        ClipboardImageJob::Dib { bytes, source_app } => {
            let (png_bytes, width, height) = dib_to_png(&bytes)?;
            let hash = blake3::hash(&png_bytes).to_hex().to_string();
            Some(PlatformEvent::ClipboardImage {
                hash,
                png_bytes,
                width,
                height,
                source_app,
            })
        }
    }
}

struct LoopState {
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    window_alive: Cell<bool>,
    image_encoder: ImageEncoder,
    launcher_messages: LauncherMessages,
    broadcast_hwnd: Cell<Option<HWND>>,
    last_external_trigger: Cell<Option<(u32, Instant)>>,
    formats: ClipFormats,
    monitor: Cell<ClipboardMonitor>,
}

// Owned only by the outer pump. Nested window messages cannot mutate registrations.
struct Bindings {
    registered_hotkeys: HashMap<i32, (u32, u32)>,
    current_toggle_hotkey: (u32, u32, String),
}

#[derive(Clone, Copy)]
struct ClipboardMonitor {
    paused: bool,
    last_seq: u32,
    retries: u8,
}

impl ClipboardMonitor {
    fn should_read(&self, seq: u32) -> bool {
        !self.paused && (seq == 0 || seq != self.last_seq)
    }
    fn success(&mut self, seq: u32) {
        self.last_seq = seq;
        self.retries = 0;
    }
    fn retry(&mut self) -> bool {
        if self.retries >= MAX_CLIPBOARD_RETRIES {
            return false;
        }
        self.retries += 1;
        true
    }
}

fn should_accept_external_message(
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

unsafe fn allow_uipi_launcher_messages(hwnd: HWND, msgs: &LauncherMessages) {
    for msg in [msgs.show, msgs.toggle] {
        if msg != 0 {
            let _ = unsafe { ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None) };
        }
    }
}

fn create_broadcast_window(hinstance: Option<HINSTANCE>) -> Option<HWND> {
    let wc = WNDCLASSW {
        lpfnWndProc: Some(broadcast_wnd_proc),
        hInstance: hinstance.unwrap_or_default(),
        lpszClassName: w!("WincastBroadcastWindow"),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    // Hidden top-level tool window (never shown) so HWND_BROADCAST messages such as
    // Wincast_Toggle, Wincast_Show, and WM_SETTINGCHANGE reach Wincast even though
    // Win32 never delivers broadcasts to HWND_MESSAGE windows.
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

fn run_loop(
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    commands: Arc<Commands>,
    wake: Arc<OwnedHandle>,
    image_encoder: ImageEncoder,
    ready_tx: mpsc::Sender<Result<isize>>,
) {
    let hinstance = unsafe { GetModuleHandleW(None) }.map(HINSTANCE::from).ok();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.unwrap_or_default(),
        lpszClassName: w!("WincastMessageWindow"),
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };

    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("WincastMessageWindow"),
            w!("Wincast"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            hinstance,
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            let _ = ready_tx.send(Err(anyhow!("CreateWindowExW failed: {err}")));
            return;
        }
    };

    let broadcast_hwnd = create_broadcast_window(hinstance);
    let launcher_messages = LauncherMessages::register();
    unsafe {
        allow_uipi_launcher_messages(hwnd, &launcher_messages);
        if let Some(bh) = broadcast_hwnd {
            allow_uipi_launcher_messages(bh, &launcher_messages);
        }
    }

    let default_mods = (MOD_ALT | MOD_NOREPEAT).0;
    let default_vk = u32::from(VK_SPACE.0);
    let mut state = Box::new(LoopState {
        on_event: Arc::clone(&on_event),
        window_alive: Cell::new(true),
        image_encoder,
        launcher_messages,
        broadcast_hwnd: Cell::new(broadcast_hwnd),
        last_external_trigger: Cell::new(None),
        formats: ClipFormats::register(),
        monitor: Cell::new(ClipboardMonitor {
            paused: false,
            last_seq: unsafe { GetClipboardSequenceNumber() },
            retries: 0,
        }),
    });
    let mut bindings = Bindings {
        registered_hotkeys: HashMap::new(),
        current_toggle_hotkey: (default_mods, default_vk, "Alt+Space".into()),
    };

    if unsafe {
        RegisterHotKey(
            Some(hwnd),
            DEFAULT_TOGGLE_HOTKEY_ID,
            HOT_KEY_MODIFIERS(default_mods),
            default_vk,
        )
    }
    .is_ok()
    {
        bindings
            .registered_hotkeys
            .insert(DEFAULT_TOGGLE_HOTKEY_ID, (default_mods, default_vk));
    }
    let low_level_hotkey_hook = {
        LOW_LEVEL_HOTKEY_STATE.with(|slot| {
            *slot.borrow_mut() = Some(LowLevelHotkeyState {
                hwnd,
                bindings: bindings.registered_hotkeys.clone(),
                held_vks: HashSet::new(),
                last_delivery: HashMap::new(),
                win_tap: None,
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
    };
    let _ = unsafe { AddClipboardFormatListener(hwnd) };
    // Both windows borrow the same stable allocation. Dispatch may synchronously
    // reenter either procedure, so only shared references escape to Win32.
    let state_ptr = std::ptr::from_ref(state.as_ref());
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        if let Some(bh) = broadcast_hwnd {
            SetWindowLongPtrW(bh, GWLP_USERDATA, state_ptr as isize);
        }
    }

    let _tray: Option<TrayIcon> = init_tray(Arc::clone(&on_event));
    MESSAGE_WINDOW_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    let _ = ready_tx.send(Ok(hwnd.0 as isize));

    let handles = [HANDLE(wake.as_raw_handle())];
    while !commands.stopped.load(Ordering::Acquire) && state.window_alive.get() {
        // Bound the wait even if SetEvent fails. PeekMessage can dispatch sent
        // messages synchronously, so check for shutdown after every iteration.
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), 5000, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if result == WAIT_FAILED || commands.stopped.load(Ordering::Acquire) {
            break;
        }
        if result == WAIT_OBJECT_0 || result == WAIT_TIMEOUT {
            handle_commands(hwnd, &state, &mut bindings, commands.take());
            // Deliver on this thread so pause and callbacks are serialized.
            if !commands.stopped.load(Ordering::Acquire)
                && let Some(event) = state.image_encoder.take_completed()
            {
                (state.on_event)(event);
            }
        }
        let mut msg = MSG::default();
        if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    drop(low_level_hotkey_hook);
    commands.stopped.store(true, Ordering::Release);
    MESSAGE_WINDOW_HWND.store(0, Ordering::SeqCst);
    let window_alive = state.window_alive.get();
    unsafe {
        if let Some(bh) = state.broadcast_hwnd.take() {
            SetWindowLongPtrW(bh, GWLP_USERDATA, 0);
            let _ = DestroyWindow(bh);
        }
        if window_alive {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID);
            let _ = RemoveClipboardFormatListener(hwnd);
            for &id in bindings.registered_hotkeys.keys() {
                let _ = UnregisterHotKey(Some(hwnd), id);
            }
            let _ = DestroyWindow(hwnd);
        }
    }
    // The windows no longer reference state. Joining the encoder is now exclusive.
    state.image_encoder.shutdown();
}

fn init_tray(on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>) -> Option<TrayIcon> {
    let menu = Menu::new();
    let _ = menu.append(&MenuItem::with_id("open", "Open Wincast", true, None));
    let _ = menu.append(&MenuItem::with_id("settings", "Settings...", true, None));
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::with_id("quit", "Quit", true, None));

    let click_cb = Arc::clone(&on_event);
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            click_cb(PlatformEvent::TrayOpen);
        }
    }));
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        match event.id().as_ref() {
            "open" => on_event(PlatformEvent::TrayOpen),
            "settings" => on_event(PlatformEvent::TraySettings),
            "quit" => on_event(PlatformEvent::TrayQuit),
            _ => {}
        }
    })));
    TrayIconBuilder::new()
        .with_tooltip("Wincast")
        .with_icon(build_tray_icon().ok()?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .ok()
}

fn build_tray_icon() -> Result<Icon> {
    let res_id = if system_uses_dark_mode() { 2 } else { 3 };
    Icon::from_resource(res_id, Some((32, 32)))
        .or_else(|_| Icon::from_resource(1, Some((32, 32))))
        .map_err(|e| anyhow!("tray icon resource {res_id} error: {e}"))
}

fn dispatch_trigger(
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

    if let Some(event) = state.launcher_messages.event(msg) {
        dispatch_external_launcher_message(state, msg, event);
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        state.broadcast_hwnd.set(None);
    }
    if msg == WM_SETTINGCHANGE {
        if lparam.0 != 0
            && unsafe { PCWSTR(lparam.0 as *const u16).to_string().ok() }.as_deref()
                == Some("ImmersiveColorSet")
        {
            (state.on_event)(PlatformEvent::ThemeChanged(system_uses_dark_mode()));
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn wnd_proc(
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
    if let Some(event) = state.launcher_messages.event(msg) {
        dispatch_external_launcher_message(state, msg, event);
        return LRESULT(0);
    }
    match msg {
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            if accept_native_hotkey(id, Instant::now()) {
                let _ = unsafe { AllowSetForegroundWindow(GetCurrentProcessId()) };
                (state.on_event)(event_for_native_hotkey(id));
            }
        }
        WM_APP_HOTKEY_FALLBACK => {
            let _ = unsafe { AllowSetForegroundWindow(GetCurrentProcessId()) };
            let id = wparam.0 as i32;
            (state.on_event)(event_for_fallback_hotkey(id));
        }
        WM_CLIPBOARDUPDATE => {
            let mut monitor = state.monitor.get();
            if !monitor.paused {
                monitor.retries = 0;
                state.monitor.set(monitor);
                unsafe { SetTimer(Some(hwnd), CLIPBOARD_TIMER_ID, CLIPBOARD_DEBOUNCE_MS, None) };
            }
        }
        WM_TIMER => {
            if wparam.0 == CLIPBOARD_TIMER_ID {
                let _ = unsafe { KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID) };
                if !state.monitor.get().paused {
                    handle_debounced_clipboard(hwnd, state);
                }
            }
        }
        WM_SETTINGCHANGE => {
            if lparam.0 != 0
                && unsafe { PCWSTR(lparam.0 as *const u16).to_string().ok() }.as_deref()
                    == Some("ImmersiveColorSet")
            {
                (state.on_event)(PlatformEvent::ThemeChanged(system_uses_dark_mode()));
            }
        }
        WM_DESTROY => unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            state.window_alive.set(false);
            MESSAGE_WINDOW_HWND.store(0, Ordering::SeqCst);
            PostQuitMessage(0);
        },
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

type Binding = (u32, u32);

fn replace_hotkey(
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

fn handle_commands(
    hwnd: HWND,
    state: &LoopState,
    bindings: &mut Bindings,
    pending: VecDeque<LoopCommand>,
) {
    for cmd in pending {
        match cmd {
            LoopCommand::RegisterHotkey { id, modifiers, vk } => unsafe {
                let requested = (modifiers, vk);
                let active = replace_hotkey(
                    bindings.registered_hotkeys.get(&id).copied(),
                    requested,
                    || {
                        let _ = UnregisterHotKey(Some(hwnd), id);
                    },
                    |(mods, key)| {
                        RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(mods), key).is_ok()
                    },
                );
                if let Some(binding) = active {
                    bindings.registered_hotkeys.insert(id, binding);
                } else {
                    bindings.registered_hotkeys.remove(&id);
                }
                if active != Some(requested) {
                    (state.on_event)(PlatformEvent::HotkeyError(format!(
                        "Could not register hotkey #{id} (already in use)"
                    )));
                }
            },
            LoopCommand::UnregisterHotkey { id } => {
                let _ = unsafe { UnregisterHotKey(Some(hwnd), id) };
                bindings.registered_hotkeys.remove(&id);
            }
            LoopCommand::UpdateToggleHotkey {
                modifiers,
                vk,
                label,
            } => {
                let mods = modifiers | MOD_NOREPEAT.0;
                if bindings.current_toggle_hotkey.0 == mods
                    && bindings.current_toggle_hotkey.1 == vk
                    && bindings
                        .registered_hotkeys
                        .contains_key(&DEFAULT_TOGGLE_HOTKEY_ID)
                {
                    bindings.current_toggle_hotkey.2 = label;
                    continue;
                }
                let prev = bindings.current_toggle_hotkey.clone();
                let had_prev = bindings
                    .registered_hotkeys
                    .remove(&DEFAULT_TOGGLE_HOTKEY_ID)
                    .is_some();
                let _ = unsafe { UnregisterHotKey(Some(hwnd), DEFAULT_TOGGLE_HOTKEY_ID) };
                if unsafe {
                    RegisterHotKey(
                        Some(hwnd),
                        DEFAULT_TOGGLE_HOTKEY_ID,
                        HOT_KEY_MODIFIERS(mods),
                        vk,
                    )
                }
                .is_ok()
                {
                    bindings
                        .registered_hotkeys
                        .insert(DEFAULT_TOGGLE_HOTKEY_ID, (mods, vk));
                    bindings.current_toggle_hotkey = (mods, vk, label);
                } else {
                    if had_prev
                        && unsafe {
                            RegisterHotKey(
                                Some(hwnd),
                                DEFAULT_TOGGLE_HOTKEY_ID,
                                HOT_KEY_MODIFIERS(prev.0),
                                prev.1,
                            )
                        }
                        .is_ok()
                    {
                        bindings
                            .registered_hotkeys
                            .insert(DEFAULT_TOGGLE_HOTKEY_ID, (prev.0, prev.1));
                    }
                    (state.on_event)(PlatformEvent::HotkeyError(format!(
                        "Could not register {label} (already in use by another app)"
                    )));
                }
            }
            LoopCommand::SetClipboardPaused(paused) => {
                let mut monitor = state.monitor.get();
                monitor.paused = paused;
                state.monitor.set(monitor);
                if paused {
                    state.image_encoder.cancel();
                    let _ = unsafe { KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID) };
                }
            }
            LoopCommand::Shutdown => return,
        }
    }
    sync_low_level_hotkey_bindings(&bindings.registered_hotkeys);
}

enum ClipboardReadError {
    Busy,
}

enum RawClipboardData {
    Files {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
    Utf16Text {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
    Png {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
    Dib {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardFormatChoice {
    Files,
    Text,
    Png,
    DibV5,
    Dib,
}

fn is_empty_or_single_line_url_or_path(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    let lower = unquoted.to_ascii_lowercase();
    let is_url = (lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("data:")
        || lower.starts_with("ftp://"))
        && !unquoted.chars().any(char::is_whitespace);
    if is_url {
        return true;
    }
    let bytes = unquoted.as_bytes();
    let is_drive_path = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc_path = unquoted.starts_with(r"\\");
    is_drive_path || is_unc_path
}

fn choose_clipboard_format(
    has_files: bool,
    has_text: bool,
    has_png: bool,
    has_dibv5: bool,
    has_dib: bool,
    peeked_text: Option<&str>,
) -> Option<ClipboardFormatChoice> {
    if has_files {
        return Some(ClipboardFormatChoice::Files);
    }
    if has_text && has_png {
        if peeked_text.is_some_and(is_empty_or_single_line_url_or_path) {
            return Some(ClipboardFormatChoice::Png);
        }
        return Some(ClipboardFormatChoice::Text);
    }
    if has_text {
        Some(ClipboardFormatChoice::Text)
    } else if has_png {
        Some(ClipboardFormatChoice::Png)
    } else if has_dibv5 {
        Some(ClipboardFormatChoice::DibV5)
    } else if has_dib {
        Some(ClipboardFormatChoice::Dib)
    } else {
        None
    }
}

fn handle_debounced_clipboard(hwnd: HWND, state: &LoopState) {
    let seq = unsafe { GetClipboardSequenceNumber() };
    if !state.monitor.get().should_read(seq) {
        return;
    }
    let snapshot = snapshot_clipboard(hwnd, &state.formats);
    let mut monitor = state.monitor.get();
    if !monitor.should_read(seq) {
        return;
    }
    match snapshot {
        Ok(raw_opt) => {
            monitor.success(seq);
            state.monitor.set(monitor);
            if let Some(raw) = raw_opt {
                dispatch_clipboard_data(raw, Arc::clone(&state.on_event), &state.image_encoder);
            }
        }
        Err(ClipboardReadError::Busy) => {
            if monitor.retry() {
                state.monitor.set(monitor);
                unsafe { SetTimer(Some(hwnd), CLIPBOARD_TIMER_ID, CLIPBOARD_DEBOUNCE_MS, None) };
            }
        }
    }
}

fn snapshot_clipboard(
    hwnd: HWND,
    fmts: &ClipFormats,
) -> std::result::Result<Option<RawClipboardData>, ClipboardReadError> {
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        return Err(ClipboardReadError::Busy);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }
    let _guard = Guard;

    if should_ignore_clipboard(fmts) {
        return Ok(None);
    }

    // A known owner that cannot be identified might be excluded. Do not
    // attribute its content to an unrelated foreground process.
    let Some(app) = resolve_clipboard_source_app() else {
        return Ok(None);
    };
    let source_app = Some(app);
    let has_files = is_format_present(CF_HDROP.0 as u32);
    let has_text = is_format_present(CF_UNICODETEXT.0 as u32);
    let has_png = fmts.png != 0 && is_format_present(fmts.png);
    let has_dibv5 = is_format_present(CF_DIBV5.0 as u32);
    let has_dib = is_format_present(CF_DIB.0 as u32);

    let (peeked_raw, peeked_str) = if !has_files && has_text && has_png {
        let raw = read_clipboard_bytes(CF_UNICODETEXT.0 as u32, MAX_CLIPBOARD_TEXT_BYTES);
        let decoded = raw.as_deref().map(decode_utf16_string).unwrap_or_default();
        (raw, Some(decoded))
    } else {
        (None, None)
    };

    match choose_clipboard_format(
        has_files,
        has_text,
        has_png,
        has_dibv5,
        has_dib,
        peeked_str.as_deref(),
    ) {
        Some(ClipboardFormatChoice::Files) => Ok(read_clipboard_bytes(
            CF_HDROP.0 as u32,
            MAX_CLIPBOARD_FILES_BYTES,
        )
        .map(|bytes| RawClipboardData::Files { bytes, source_app })),
        Some(ClipboardFormatChoice::Text) => {
            if let Some(bytes) = peeked_raw
                .or_else(|| read_clipboard_bytes(CF_UNICODETEXT.0 as u32, MAX_CLIPBOARD_TEXT_BYTES))
            {
                return Ok(Some(RawClipboardData::Utf16Text { bytes, source_app }));
            }
            if has_png
                && let Some(bytes) = read_clipboard_bytes(fmts.png, MAX_CLIPBOARD_IMAGE_BYTES)
            {
                return Ok(Some(RawClipboardData::Png { bytes, source_app }));
            }
            Ok(None)
        }
        Some(ClipboardFormatChoice::Png) => {
            Ok(read_clipboard_bytes(fmts.png, MAX_CLIPBOARD_IMAGE_BYTES)
                .map(|bytes| RawClipboardData::Png { bytes, source_app }))
        }
        Some(ClipboardFormatChoice::DibV5) => {
            if let Some(bytes) = read_clipboard_bytes(CF_DIBV5.0 as u32, MAX_CLIPBOARD_IMAGE_BYTES)
            {
                return Ok(Some(RawClipboardData::Dib { bytes, source_app }));
            }
            if has_dib
                && let Some(bytes) =
                    read_clipboard_bytes(CF_DIB.0 as u32, MAX_CLIPBOARD_IMAGE_BYTES)
            {
                return Ok(Some(RawClipboardData::Dib { bytes, source_app }));
            }
            Ok(None)
        }
        Some(ClipboardFormatChoice::Dib) => Ok(read_clipboard_bytes(
            CF_DIB.0 as u32,
            MAX_CLIPBOARD_IMAGE_BYTES,
        )
        .map(|bytes| RawClipboardData::Dib { bytes, source_app })),
        None => Ok(None),
    }
}

fn dispatch_clipboard_data(
    raw: RawClipboardData,
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    image_encoder: &ImageEncoder,
) {
    match raw {
        RawClipboardData::Files { bytes, source_app } => {
            if let Some(ev) = decode_dropfiles_clipboard(&bytes, source_app) {
                on_event(ev);
            }
        }
        RawClipboardData::Utf16Text { bytes, source_app } => {
            if let Some(ev) = decode_utf16_clipboard_text(&bytes, source_app) {
                on_event(ev);
            }
        }
        RawClipboardData::Png { bytes, source_app } => {
            image_encoder.submit(ClipboardImageJob::Png { bytes, source_app });
        }
        RawClipboardData::Dib { bytes, source_app } => {
            image_encoder.submit(ClipboardImageJob::Dib { bytes, source_app });
        }
    }
}

fn resolve_clipboard_source_app() -> Option<String> {
    let owner = unsafe { GetClipboardOwner() }.ok();
    identify_source(
        owner,
        || unsafe { GetForegroundWindow() },
        window_process_stem,
    )
}

fn identify_source(
    owner: Option<HWND>,
    foreground: impl FnOnce() -> HWND,
    identify: impl FnOnce(HWND) -> Option<String>,
) -> Option<String> {
    // Only ownerless clipboard data may use the foreground heuristic.
    let hwnd = owner.unwrap_or_else(foreground);
    if hwnd.is_invalid() {
        return None;
    }
    identify(hwnd)
}

fn window_process_stem(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let path = query_process_path(|buf| {
        let mut len = buf.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .map(|()| len as usize)
        .map_err(|err| err.code())
    });
    let _ = unsafe { CloseHandle(handle) };
    let stem = Path::new(&path?).file_stem()?.to_str()?.to_owned();
    (!stem.is_empty()).then_some(stem)
}

fn query_process_path(
    mut query: impl FnMut(&mut [u16]) -> Result<usize, HRESULT>,
) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    loop {
        match query(&mut buf) {
            Ok(len) => return String::from_utf16(buf.get(..len)?).ok(),
            Err(code)
                if code == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0)
                    && buf.len() < 32768 =>
            {
                buf.resize(buf.len() * 2, 0);
            }
            Err(_) => return None,
        }
    }
}

fn decode_utf16_string(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16_clipboard_text(raw: &[u8], source_app: Option<String>) -> Option<PlatformEvent> {
    let text = decode_utf16_string(raw);
    if text.trim().is_empty() {
        return None;
    }
    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    Some(PlatformEvent::ClipboardText {
        hash,
        text,
        source_app,
    })
}

fn parse_dropfiles_payload(raw: &[u8]) -> Vec<PathBuf> {
    if raw.len() < size_of::<DROPFILES>() {
        return Vec::new();
    }
    let p_files = u32::from_le_bytes(raw[0..4].try_into().unwrap_or([0; 4])) as usize;
    let f_wide = i32::from_le_bytes(raw[16..20].try_into().unwrap_or([0; 4])) != 0;
    if p_files < size_of::<DROPFILES>() || p_files >= raw.len() {
        return Vec::new();
    }
    let data = &raw[p_files..];
    let mut paths = Vec::new();
    if f_wide {
        let mut current = Vec::new();
        for chunk in data.as_chunks::<2>().0 {
            let unit = u16::from_le_bytes(*chunk);
            if unit == 0 {
                if current.is_empty() {
                    break;
                }
                paths.push(PathBuf::from(OsString::from_wide(&current)));
                current.clear();
            } else {
                current.push(unit);
            }
        }
        if !current.is_empty() {
            paths.push(PathBuf::from(OsString::from_wide(&current)));
        }
    } else {
        for part in data.split(|&b| b == 0) {
            if part.is_empty() {
                break;
            }
            if let Some(s) = decode_ansi_path(part)
                && !s.is_empty()
            {
                paths.push(PathBuf::from(s));
            }
        }
    }
    paths
}

fn decode_ansi_path(part: &[u8]) -> Option<OsString> {
    if part.is_empty() {
        return None;
    }
    let len = i32::try_from(part.len()).ok()?;
    // SAFETY: `part` is a valid byte slice and `MultiByteToWideChar` only reads `len` bytes.
    let needed =
        unsafe { MultiByteToWideChar(CP_ACP, 0, part.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` has room for the required UTF-16 code units returned by the sizing call.
    let written =
        unsafe { MultiByteToWideChar(CP_ACP, 0, part.as_ptr(), len, wide.as_mut_ptr(), needed) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(OsString::from_wide(&wide))
}

fn hash_file_paths(paths: &[PathBuf]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"files:\n");
    for (i, path) in paths.iter().enumerate() {
        if i > 0 {
            hasher.update(b"\n");
        }
        let normalized = path.to_string_lossy().replace('/', "\\").to_lowercase();
        hasher.update(normalized.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn decode_dropfiles_clipboard(raw: &[u8], source_app: Option<String>) -> Option<PlatformEvent> {
    let paths = parse_dropfiles_payload(raw);
    if paths.is_empty() {
        return None;
    }
    let hash = hash_file_paths(&paths);
    Some(PlatformEvent::ClipboardFiles {
        hash,
        paths,
        source_app,
    })
}

fn should_ignore_clipboard(fmts: &ClipFormats) -> bool {
    [
        fmts.exclude_monitor,
        fmts.viewer_ignore,
        fmts.wincast_ignore,
    ]
    .iter()
    .any(|&f| f != 0 && is_format_present(f))
        || (fmts.can_include_history != 0
            && is_format_present(fmts.can_include_history)
            && read_clipboard_bytes(fmts.can_include_history, 16)
                .is_some_and(|b| b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0))
}

fn is_format_present(fmt: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(fmt).is_ok() }
}

fn read_clipboard_bytes(fmt: u32, max_bytes: usize) -> Option<Vec<u8>> {
    let hglobal = HGLOBAL(unsafe { GetClipboardData(fmt) }.ok()?.0);
    let len = unsafe { GlobalSize(hglobal) };
    if len == 0 || len > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return None;
    }
    let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec() };
    let _ = unsafe { GlobalUnlock(hglobal) };
    Some(data)
}

fn probe_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = png::Decoder::new(bytes).read_info().ok()?;
    Some((reader.info().width, reader.info().height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};

    #[test]
    fn launcher_messages_distinguish_show_and_toggle() {
        let messages = LauncherMessages::register();
        let show = unsafe { RegisterWindowMessageW(w!("Wincast_Show")) };
        let toggle = unsafe { RegisterWindowMessageW(w!("Wincast_Toggle")) };
        assert!(matches!(
            messages.event(show),
            Some(PlatformEvent::ShowLauncher)
        ));
        assert!(matches!(
            messages.event(toggle),
            Some(PlatformEvent::ToggleLauncher)
        ));
        assert!(messages.event(WM_HOTKEY).is_none());
        assert!(LauncherMessages { show: 0, toggle: 0 }.event(0).is_none());
    }

    #[test]
    fn fallback_hotkey_uses_tracked_left_right_modifiers() {
        let held = HashSet::from([u32::from(VK_LCONTROL.0), u32::from(VK_LMENU.0)]);
        assert!(fallback_modifiers_match(
            MOD_ALT.0 | MOD_CONTROL.0,
            LLKHF_ALTDOWN.0,
            &held,
        ));
        assert!(!fallback_modifiers_match(MOD_ALT.0, LLKHF_ALTDOWN.0, &held));
        assert!(!fallback_modifiers_match(
            MOD_ALT.0 | MOD_SHIFT.0,
            LLKHF_ALTDOWN.0,
            &held,
        ));
        let win_held = HashSet::from([u32::from(VK_LWIN.0), u32::from(VK_LSHIFT.0)]);
        assert!(fallback_modifiers_match(
            MOD_WIN.0 | MOD_SHIFT.0,
            0,
            &win_held,
        ));
        assert!(!fallback_modifiers_match(MOD_SHIFT.0, 0, &win_held));
    }

    #[test]
    fn win_tap_passes_chords_and_only_fires_on_uninterrupted_release() {
        let hwnd = HWND(1234 as *mut c_void);
        let mut state = LowLevelHotkeyState {
            hwnd,
            bindings: HashMap::new(),
            held_vks: HashSet::new(),
            last_delivery: HashMap::new(),
            win_tap: None,
        };
        let t0 = Instant::now();
        let lwin = u32::from(VK_LWIN.0);
        let rwin = u32::from(VK_RWIN.0);
        let key_h = u32::from(b'H');

        // Bare LWin tap: down passes through, up returns BareWinTap.
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t0, |_| false),
            HookAction::Pass
        );
        assert!(state.held_vks.contains(&lwin));
        assert_eq!(
            state.process_key_event(lwin, 0, 0, false, t0 + Duration::from_millis(80), |_| false),
            HookAction::BareWinTap {
                hwnd,
                vk: lwin,
                should_deliver: true,
            }
        );
        assert!(!state.held_vks.contains(&lwin));

        // Rapid second tap inside dedup window still masks Start menu, suppresses duplicate delivery.
        state
            .last_delivery
            .insert(WIN_TAP_HOTKEY_ID, t0 + Duration::from_millis(80));
        assert_eq!(
            state.process_key_event(rwin, 0, 0, true, t0 + Duration::from_millis(120), |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(rwin, 0, 0, false, t0 + Duration::from_millis(150), |_| {
                false
            }),
            HookAction::BareWinTap {
                hwnd,
                vk: rwin,
                should_deliver: false,
            }
        );

        // Win+H chord: Win down passes, H down/up interrupts, Win up passes.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t1, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(key_h, 0, 0, true, t1, |_| true),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(key_h, 0, 0, false, t1, |_| true),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(lwin, 0, 0, false, t1, |_| false),
            HookAction::Pass
        );
    }

    #[test]
    fn win_tap_handles_injected_events_and_stale_held_keys() {
        let hwnd = HWND(5678 as *mut c_void);
        let mut state = LowLevelHotkeyState {
            hwnd,
            bindings: HashMap::new(),
            held_vks: HashSet::new(),
            last_delivery: HashMap::new(),
            win_tap: None,
        };
        let t0 = Instant::now();
        let lwin = u32::from(VK_LWIN.0);
        let lctrl = u32::from(VK_LCONTROL.0);

        // Own tagged injected events do not disturb an active tap.
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t0, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(
                u32::from(WIN_START_MASK_VK),
                LLKHF_INJECTED.0,
                WINCAST_INJECTED_TAG,
                true,
                t0,
                |_| false
            ),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(lwin, 0, 0, false, t0 + Duration::from_millis(50), |_| false),
            HookAction::BareWinTap {
                hwnd,
                vk: lwin,
                should_deliver: true,
            }
        );

        // Foreign injected event (e.g. MotionWM StartMask::Chord above Wincast) interrupts tap.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t1, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(0xE8, LLKHF_INJECTED.0, 0x4D57_4D4B, true, t1, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(lwin, 0, 0, false, t1, |_| false),
            HookAction::Pass
        );

        // Foreign injected Win-up (e.g. MotionWM StartMask::Release above Wincast) clears held LWin.
        let t2 = t0 + Duration::from_secs(2);
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t2, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(lwin, LLKHF_INJECTED.0, 0x4D57_5755, false, t2, |_| false),
            HookAction::Pass
        );
        assert!(!state.held_vks.contains(&lwin));
        assert!(state.win_tap.is_none());

        // Non-matching foreign injected Win-up (RWin up while LWin is down) interrupts LWin tap.
        let rwin = u32::from(VK_RWIN.0);
        let t2b = t0 + Duration::from_millis(2500);
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t2b, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(rwin, LLKHF_INJECTED.0, 0x1234, false, t2b, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(lwin, 0, 0, false, t2b, |_| false),
            HookAction::Pass
        );

        // Foreign injected key-downs still match fallback hotkeys without creating a Win-tap candidate.
        let alt = u32::from(VK_LMENU.0);
        let space = u32::from(VK_SPACE.0);
        state.bindings.insert(
            DEFAULT_TOGGLE_HOTKEY_ID,
            ((MOD_ALT | MOD_NOREPEAT).0, space),
        );
        let t2c = t0 + Duration::from_millis(2800);
        assert_eq!(
            state.process_key_event(alt, LLKHF_INJECTED.0, 0, true, t2c, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(
                space,
                LLKHF_INJECTED.0 | LLKHF_ALTDOWN.0,
                0,
                true,
                t2c,
                |_| false
            ),
            HookAction::PostFallbacks {
                hwnd,
                ids: vec![DEFAULT_TOGGLE_HOTKEY_ID],
            }
        );
        assert_eq!(
            state.process_key_event(space, LLKHF_INJECTED.0, 0, false, t2c, |_| false),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(alt, LLKHF_INJECTED.0, 0, false, t2c, |_| false),
            HookAction::Pass
        );
        assert!(state.held_vks.is_empty());
        assert!(state.win_tap.is_none());
        // Injected Win-down does not start a bare-Win tap candidate.
        assert_eq!(
            state.process_key_event(lwin, LLKHF_INJECTED.0, 0, true, t2c, |_| false),
            HookAction::Pass
        );
        assert!(state.win_tap.is_none());
        assert_eq!(
            state.process_key_event(lwin, LLKHF_INJECTED.0, 0, false, t2c, |_| false),
            HookAction::Pass
        );
        state.bindings.clear();

        // Holding another physical modifier blocks bare Win tap; stale keys (not physically down) are pruned.
        let t3 = t0 + Duration::from_secs(3);
        state.held_vks.insert(lctrl);
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t3, |vk| vk == lctrl),
            HookAction::Pass
        );
        assert_eq!(
            state.process_key_event(lwin, 0, 0, false, t3, |vk| vk == lctrl),
            HookAction::Pass
        );
        assert!(state.held_vks.contains(&lctrl));

        // Missed key-up (e.g. after Win+L): stale key is pruned on next Win-down so bare tap works.
        let t4 = t0 + Duration::from_secs(4);
        assert_eq!(
            state.process_key_event(lwin, 0, 0, true, t4, |_| false),
            HookAction::Pass
        );
        assert!(!state.held_vks.contains(&lctrl));
        assert_eq!(
            state.process_key_event(lwin, 0, 0, false, t4, |_| false),
            HookAction::BareWinTap {
                hwnd,
                vk: lwin,
                should_deliver: true,
            }
        );
    }

    #[test]
    fn start_menu_mask_inputs_are_balanced_and_tagged() {
        for vk in [u32::from(VK_LWIN.0), u32::from(VK_RWIN.0)] {
            let inputs = build_start_menu_mask_inputs(vk);
            assert_eq!(inputs.len(), 3);
            for input in &inputs {
                assert_eq!(input.r#type, INPUT_KEYBOARD);
                let ki = unsafe { input.Anonymous.ki };
                assert_eq!(ki.dwExtraInfo, WINCAST_INJECTED_TAG);
            }
            let ki0 = unsafe { inputs[0].Anonymous.ki };
            let ki1 = unsafe { inputs[1].Anonymous.ki };
            let ki2 = unsafe { inputs[2].Anonymous.ki };
            assert_eq!(ki0.wVk.0, WIN_START_MASK_VK);
            assert_eq!(ki0.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(ki1.wVk.0, WIN_START_MASK_VK);
            assert_eq!(ki1.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(ki2.wVk.0, vk as u16);
            assert_eq!(ki2.wScan, vk as u16);
            assert_eq!(ki2.dwFlags, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP);
        }
    }

    #[test]
    fn hotkey_event_mapping_distinguishes_native_and_fallback_ids() {
        assert!(matches!(
            event_for_native_hotkey(DEFAULT_TOGGLE_HOTKEY_ID),
            PlatformEvent::ToggleLauncher
        ));
        assert!(matches!(
            event_for_native_hotkey(WIN_TAP_HOTKEY_ID),
            PlatformEvent::HotkeyTriggered {
                id: WIN_TAP_HOTKEY_ID
            }
        ));
        assert!(matches!(
            event_for_fallback_hotkey(DEFAULT_TOGGLE_HOTKEY_ID),
            PlatformEvent::ToggleLauncher
        ));
        assert!(matches!(
            event_for_fallback_hotkey(WIN_TAP_HOTKEY_ID),
            PlatformEvent::ToggleLauncher
        ));
        assert!(matches!(
            event_for_fallback_hotkey(99),
            PlatformEvent::HotkeyTriggered { id: 99 }
        ));
    }

    #[test]
    fn external_trigger_dedup_suppresses_duplicate_burst_only() {
        let base = Instant::now();
        let mut last = None;
        assert!(should_accept_external_message(&mut last, 0xC100, base));
        // Duplicate same message within 50ms (e.g. caller sent both targeted + broadcast) is suppressed.
        assert!(!should_accept_external_message(
            &mut last,
            0xC100,
            base + Duration::from_millis(20),
        ));
        // A different message ID is accepted immediately.
        assert!(should_accept_external_message(
            &mut last,
            0xC101,
            base + Duration::from_millis(25),
        ));
        // Same message after the dedup window elapses is accepted again.
        assert!(should_accept_external_message(
            &mut last,
            0xC101,
            base + Duration::from_millis(90),
        ));
    }

    #[test]
    fn choose_clipboard_format_priorities() {
        // Priority 1: Files always win.
        assert_eq!(
            choose_clipboard_format(true, true, true, true, true, Some("hello world")),
            Some(ClipboardFormatChoice::Files)
        );
        // Priority 2: PNG + URL / file path / whitespace prefers PNG.
        assert_eq!(
            choose_clipboard_format(
                false,
                true,
                true,
                true,
                true,
                Some("https://example.com/photo.png")
            ),
            Some(ClipboardFormatChoice::Png)
        );
        assert_eq!(
            choose_clipboard_format(
                false,
                true,
                true,
                false,
                false,
                Some(r"C:\Users\me\shot.png")
            ),
            Some(ClipboardFormatChoice::Png)
        );
        assert_eq!(
            choose_clipboard_format(false, true, true, false, false, Some("   \t\n ")),
            Some(ClipboardFormatChoice::Png)
        );
        // Priority 2: PNG + normal text or multiline text prefers Text.
        assert_eq!(
            choose_clipboard_format(false, true, true, true, false, Some("Hello world")),
            Some(ClipboardFormatChoice::Text)
        );
        assert_eq!(
            choose_clipboard_format(
                false,
                true,
                true,
                false,
                false,
                Some("https://example.com\nsecond line")
            ),
            Some(ClipboardFormatChoice::Text)
        );
        // Priority 3: Text -> PNG -> DibV5 -> Dib.
        assert_eq!(
            choose_clipboard_format(false, true, false, true, true, None),
            Some(ClipboardFormatChoice::Text)
        );
        assert_eq!(
            choose_clipboard_format(false, false, true, true, true, None),
            Some(ClipboardFormatChoice::Png)
        );
        assert_eq!(
            choose_clipboard_format(false, false, false, true, true, None),
            Some(ClipboardFormatChoice::DibV5)
        );
        assert_eq!(
            choose_clipboard_format(false, false, false, false, true, None),
            Some(ClipboardFormatChoice::Dib)
        );
        assert_eq!(
            choose_clipboard_format(false, false, false, false, false, None),
            None
        );
    }

    #[test]
    fn decodes_null_terminated_utf16_and_rejects_whitespace_only() {
        let wide: Vec<u16> = "hello\0ignored".encode_utf16().collect();
        let bytes: Vec<u8> = wide.into_iter().flat_map(u16::to_le_bytes).collect();
        match decode_utf16_clipboard_text(&bytes, Some("Code".into())) {
            Some(PlatformEvent::ClipboardText {
                text, source_app, ..
            }) => {
                assert_eq!(text, "hello");
                assert_eq!(source_app.as_deref(), Some("Code"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(decode_utf16_clipboard_text(&[0, 0], None).is_none());

        let ws: Vec<u8> = "  \t\r\n  \0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(decode_utf16_clipboard_text(&ws, None).is_none());
    }

    #[test]
    fn decodes_utf16_and_ansi_dropfiles_and_skips_empty() {
        let hdr_len = size_of::<DROPFILES>();
        let mut wide_raw = vec![0u8; hdr_len];
        wide_raw[0..4].copy_from_slice(&(hdr_len as u32).to_le_bytes());
        wide_raw[16..20].copy_from_slice(&1i32.to_le_bytes());
        for unit in r"C:\a.txt"
            .encode_utf16()
            .chain([0])
            .chain(r"D:\b\c.png".encode_utf16())
            .chain([0, 0])
        {
            wide_raw.extend_from_slice(&unit.to_le_bytes());
        }
        match decode_dropfiles_clipboard(&wide_raw, Some("explorer".into())) {
            Some(PlatformEvent::ClipboardFiles {
                hash,
                paths,
                source_app,
            }) => {
                assert!(!hash.is_empty());
                assert_eq!(
                    paths,
                    vec![PathBuf::from(r"C:\a.txt"), PathBuf::from(r"D:\b\c.png")]
                );
                assert_eq!(source_app.as_deref(), Some("explorer"));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let mut ansi_raw = vec![0u8; hdr_len];
        ansi_raw[0..4].copy_from_slice(&(hdr_len as u32).to_le_bytes());
        ansi_raw.extend_from_slice(b"C:\\one.txt\0\0");
        assert_eq!(
            parse_dropfiles_payload(&ansi_raw),
            vec![PathBuf::from(r"C:\one.txt")]
        );

        let mut empty_raw = vec![0u8; hdr_len];
        empty_raw[0..4].copy_from_slice(&(hdr_len as u32).to_le_bytes());
        empty_raw[16..20].copy_from_slice(&1i32.to_le_bytes());
        empty_raw.extend_from_slice(&[0, 0]);
        assert!(decode_dropfiles_clipboard(&empty_raw, None).is_none());
    }

    #[test]
    fn cf_dib_conversion_from_bitmapinfoheader() {
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: 1,
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut dib = unsafe {
            std::slice::from_raw_parts(
                (&header as *const BITMAPINFOHEADER).cast::<u8>(),
                size_of::<BITMAPINFOHEADER>(),
            )
        }
        .to_vec();
        dib.extend_from_slice(&[10, 20, 30, 0]);
        let (png_bytes, w, h) = dib_to_png(&dib).unwrap();
        assert_eq!((w, h), (1, 1));
        assert!(png_bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn win_tap_repeat_and_dual_win() {
        let (l, r) = (u32::from(VK_LWIN.0), u32::from(VK_RWIN.0));
        let now = Instant::now();
        for (keys, expected) in [
            (vec![(l, true), (l, true), (l, false)], 1),
            (vec![(l, true), (r, true), (l, false), (r, false)], 0),
            (vec![(l, true), (r, true), (r, false), (l, false)], 0),
        ] {
            let mut state = LowLevelHotkeyState::default();
            let mut taps = 0;
            for (vk, down) in keys {
                match state.process_key_event(vk, 0, 0, down, now, |_| true) {
                    HookAction::Pass => {}
                    HookAction::BareWinTap {
                        should_deliver: true,
                        ..
                    } if !down => taps += 1,
                    other => panic!("unexpected action {other:?}"),
                }
            }
            assert_eq!(taps, expected);
        }
    }

    #[test]
    fn native_fallback_dedup_boundary() {
        let mut state = LowLevelHotkeyState::default();
        state.bindings.insert(9, (0, 65));
        let now = Instant::now();
        assert!(matches!(
            state.match_fallback_hotkeys(65, 0, now),
            HookAction::PostFallbacks { .. }
        ));
        LOW_LEVEL_HOTKEY_STATE.with(|slot| slot.replace(Some(state)));
        assert!(!accept_native_hotkey(9, now + Duration::from_millis(119)));
        assert!(accept_native_hotkey(10, now + Duration::from_millis(119)));
        assert!(accept_native_hotkey(9, now + Duration::from_millis(120)));
        LOW_LEVEL_HOTKEY_STATE.with(|slot| slot.take());
    }

    #[test]
    fn hotkey_replace_rollback_matrix() {
        let old = (1, 65);
        let new = (2, 66);
        assert_eq!(
            replace_hotkey(Some(old), old, || panic!(), |_| panic!()),
            Some(old)
        );
        for restored in [true, false] {
            let mut removed = 0;
            let mut attempts = Vec::new();
            let active = replace_hotkey(
                Some(old),
                new,
                || removed += 1,
                |binding| {
                    attempts.push(binding);
                    binding == old && restored
                },
            );
            assert_eq!(removed, 1);
            assert_eq!(attempts, [new, old]);
            assert_eq!(active, restored.then_some(old));
        }
    }

    #[test]
    fn clipboard_retry_and_pause() {
        let mut monitor = ClipboardMonitor {
            paused: false,
            last_seq: 0,
            retries: 0,
        };
        assert!(monitor.retry());
        assert!(monitor.retry());
        assert!(!monitor.retry());
        monitor.success(42);
        assert_eq!(monitor.retries, 0);
        assert!(!monitor.should_read(42));
        assert!(monitor.should_read(43));
        monitor.success(0);
        assert!(monitor.should_read(0));
        monitor.paused = true;
        assert!(!monitor.should_read(0));
        assert!(!monitor.should_read(43));
    }

    fn idle_encoder() -> ImageEncoder {
        ImageEncoder {
            queue: Arc::new((Mutex::new(ImageEncodeQueue::default()), Condvar::new())),
            join: None,
        }
    }

    fn png_job() -> ClipboardImageJob {
        ClipboardImageJob::Png {
            bytes: vec![],
            source_app: None,
        }
    }

    #[test]
    fn image_queue_generation() {
        let mut encoder = idle_encoder();
        encoder.queue.0.lock().unwrap().next_seq = u32::MAX - 1;
        encoder.submit(png_job());
        assert!(image_job_is_current(&encoder.queue, u32::MAX));
        encoder.submit(png_job());
        assert!(!image_job_is_current(&encoder.queue, u32::MAX));
        assert!(image_job_is_current(&encoder.queue, 1));
        assert_eq!(
            encoder.queue.0.lock().unwrap().pending.as_ref().unwrap().0,
            1
        );
        encoder.shutdown();
        assert!(!image_job_is_current(&encoder.queue, 1));
        assert!(encoder.queue.0.lock().unwrap().pending.is_none());
    }

    fn wide_dropfiles(units: impl IntoIterator<Item = u16>) -> Vec<u8> {
        let len = size_of::<DROPFILES>();
        let mut raw = vec![0; len];
        raw[..4].copy_from_slice(&(len as u32).to_le_bytes());
        raw[16..20].copy_from_slice(&1i32.to_le_bytes());
        raw.extend(units.into_iter().flat_map(u16::to_le_bytes));
        raw
    }

    #[test]
    fn dropfiles_malformed_boundaries() {
        let path = r"C:\folder\🚀.txt";
        let mut raw = wide_dropfiles(path.encode_utf16());
        assert!(parse_dropfiles_payload(&raw[..19]).is_empty());
        assert_eq!(parse_dropfiles_payload(&raw), [PathBuf::from(path)]);
        raw.push(0xff);
        assert_eq!(parse_dropfiles_payload(&raw), [PathBuf::from(path)]);
        let mut raw = wide_dropfiles(path.encode_utf16().chain([0, 0, 65, 0]));
        assert_eq!(parse_dropfiles_payload(&raw), [PathBuf::from(path)]);
        for offset in [0, 19, raw.len() as u32, u32::MAX] {
            raw[..4].copy_from_slice(&offset.to_le_bytes());
            assert!(parse_dropfiles_payload(&raw).is_empty());
        }
    }

    #[test]
    fn synchronous_callback_can_reenter_trigger_filter() {
        let last = Cell::new(None);
        let now = Instant::now();
        let nested = Cell::new(false);
        dispatch_trigger(&last, 1, now, || {
            dispatch_trigger(&last, 1, now, || panic!("duplicate"));
            dispatch_trigger(&last, 2, now, || nested.set(true));
        });
        assert!(nested.get());
    }

    #[test]
    fn shutdown_bypasses_poisoned_or_locked_queue() {
        let commands = Commands::default();
        let _ = std::panic::catch_unwind(|| {
            let _held = commands.pending.lock().unwrap();
            panic!("poison command queue");
        });
        commands.push(LoopCommand::SetClipboardPaused(true));
        assert_eq!(commands.take().len(), 1);
        let _held = commands.pending.lock().unwrap_err().into_inner();
        commands.push(LoopCommand::Shutdown);
        assert!(commands.stopped.load(Ordering::Acquire));
    }

    #[test]
    fn inaccessible_owner_never_uses_foreground() {
        let hwnd = HWND(1 as *mut c_void);
        assert_eq!(identify_source(Some(hwnd), || panic!(), |_| None), None);
        assert_eq!(
            identify_source(None, || hwnd, |_| Some("editor".into())).as_deref(),
            Some("editor")
        );
        assert!(identify_source(None, HWND::default, |_| panic!()).is_none());
    }

    #[test]
    fn process_path_retries_only_insufficient_buffer() {
        let long = "a".repeat(2500);
        let mut sizes = Vec::new();
        let path = query_process_path(|buf| {
            sizes.push(buf.len());
            if buf.len() <= long.len() {
                return Err(HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0));
            }
            buf[..long.len()].fill(97);
            Ok(long.len())
        });
        assert_eq!(sizes, [1024, 2048, 4096]);
        assert_eq!(path, Some(long));
        assert!(
            query_process_path(|buf| {
                assert_eq!(buf.len(), 1024);
                Err(HRESULT::from_win32(5))
            })
            .is_none()
        );
    }

    #[test]
    fn pause_discards_pending_in_flight_and_completed_images() {
        let encoder = idle_encoder();
        encoder.submit(png_job());
        encoder.cancel();
        assert!(encoder.queue.0.lock().unwrap().pending.is_none());
        assert!(!complete_image(&encoder.queue, 1, PlatformEvent::TrayOpen));
        encoder.submit(png_job());
        assert!(complete_image(&encoder.queue, 2, PlatformEvent::TrayOpen));
        encoder.cancel();
        assert!(encoder.take_completed().is_none());
        encoder.submit(png_job());
        assert!(!complete_image(&encoder.queue, 1, PlatformEvent::TrayOpen));
        assert!(complete_image(&encoder.queue, 3, PlatformEvent::TrayOpen));
        assert!(encoder.take_completed().is_some());
    }

    #[test]
    fn dropfiles_preserves_unpaired_surrogates() {
        let units = [67, 58, 92, 0xd800, 46, 97];
        let raw = wide_dropfiles(units.into_iter().chain([0, 0]));
        assert_eq!(
            parse_dropfiles_payload(&raw),
            [PathBuf::from(OsString::from_wide(&units))]
        );
    }
}
