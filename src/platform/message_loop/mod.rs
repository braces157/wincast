mod bindings;
mod clipboard;
mod clipboard_decode;
mod hotkeys;
mod image_encoder;
mod instance;
mod tray;

#[cfg(test)]
mod tests;

use anyhow::{Result, anyhow};
use bindings::{Bindings, handle_commands, register_binding};
use clipboard::{
    CLIPBOARD_DEBOUNCE_MS, CLIPBOARD_TIMER_ID, ClipFormats, ClipboardMonitor, MonitorMode,
    handle_debounced_clipboard,
};
pub(crate) use hotkeys::WINCAST_INJECTED_TAG;
pub use hotkeys::{HOTKEY_HELPER_FLAG, run_hotkey_helper};
use hotkeys::{LowLevelHotkeyHook, event_for_fallback_hotkey, event_for_native_hotkey};
use image_encoder::ImageEncoder;
pub use instance::{ExistingInstanceAction, signal_existing_instance};
use instance::{
    LauncherMessages, allow_uipi_launcher_messages, create_broadcast_window, handle_shared_message,
};
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
use tray::init_tray;
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WAIT_FAILED, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, SetEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_NOREPEAT, UnregisterHotKey, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetWindowLongPtrW, HWND_MESSAGE, KillTimer, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT,
    RegisterClassW, RegisterWindowMessageW, SetTimer, SetWindowLongPtrW, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY, WM_HOTKEY, WM_QUIT,
    WM_TIMER, WNDCLASSW,
};
use windows::core::w;

pub const DEFAULT_TOGGLE_HOTKEY_ID: i32 = 1;
pub const WIN_TAP_HOTKEY_ID: i32 = 2;
const WM_APP_HOTKEY_FALLBACK: u32 = WM_APP + 2;
const WM_APP_HOTKEY_HELPER_EXITED: u32 = WM_APP + 3;

static MESSAGE_WINDOW_HWND: AtomicIsize = AtomicIsize::new(0);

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
        capture_epoch: u64,
    },
    ClipboardImage {
        hash: String,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        source_app: Option<String>,
        capture_epoch: u64,
    },
    ClipboardFiles {
        hash: String,
        paths: Vec<PathBuf>,
        source_app: Option<String>,
        capture_epoch: u64,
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
    pub fn start_with_clear_epoch(
        clear_epoch: Arc<AtomicU64>,
        on_event: impl Fn(PlatformEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync> = Arc::new(on_event);
        let commands = Arc::new(Commands::default());
        // Auto-reset events coalesce sends without consuming Win32 message queue slots.
        let event = unsafe { CreateEventW(None, false, false, None)? };
        // SAFETY: CreateEventW returned a fresh handle and transfers ownership to us.
        let wake = Arc::new(unsafe { OwnedHandle::from_raw_handle(event.0) });
        let image_encoder = ImageEncoder::spawn(Arc::clone(&wake), Arc::clone(&clear_epoch))?;
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let th_commands = Arc::clone(&commands);
        let th_wake = Arc::clone(&wake);
        let join = std::thread::Builder::new()
            .name("wincast-win32-loop".to_string())
            .spawn(move || {
                run_loop(
                    on_event,
                    th_commands,
                    th_wake,
                    clear_epoch,
                    image_encoder,
                    ready_tx,
                )
            })?;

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

struct LoopState {
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    window_alive: Cell<bool>,
    clear_epoch: Arc<AtomicU64>,
    image_encoder: ImageEncoder,
    launcher_messages: LauncherMessages,
    broadcast_hwnd: Cell<Option<HWND>>,
    last_external_trigger: Cell<Option<(u32, Instant)>>,
    formats: ClipFormats,
    monitor: Cell<ClipboardMonitor>,
    hotkey_hook: Option<LowLevelHotkeyHook>,
    taskbar_created_msg: u32,
}

fn run_loop(
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    commands: Arc<Commands>,
    wake: Arc<OwnedHandle>,
    clear_epoch: Arc<AtomicU64>,
    image_encoder: ImageEncoder,
    ready_tx: mpsc::Sender<Result<()>>,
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
    let mut bindings = Bindings::new();
    register_binding(
        hwnd,
        &mut bindings,
        DEFAULT_TOGGLE_HOTKEY_ID,
        (default_mods, default_vk),
    );
    let hotkey_hook = LowLevelHotkeyHook::install(hwnd, &bindings);
    let mut state = Box::new(LoopState {
        on_event: Arc::clone(&on_event),
        window_alive: Cell::new(true),
        clear_epoch,
        image_encoder,
        launcher_messages,
        broadcast_hwnd: Cell::new(broadcast_hwnd),
        last_external_trigger: Cell::new(None),
        formats: ClipFormats::register(),
        monitor: Cell::new(ClipboardMonitor {
            mode: MonitorMode::Idle,
            last_seq: unsafe { GetClipboardSequenceNumber() },
        }),
        hotkey_hook,
        taskbar_created_msg: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
    });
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

    let _tray = init_tray(on_event);
    MESSAGE_WINDOW_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    let _ = ready_tx.send(Ok(()));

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
        let pending = commands.take();
        if !pending.is_empty() {
            handle_commands(
                hwnd,
                &state,
                &mut bindings,
                state.hotkey_hook.as_ref(),
                pending,
            );
        }
        // Deliver on this thread so pause and callbacks are serialized.
        if !commands.stopped.load(Ordering::Acquire)
            && let Some(event) = state.image_encoder.take_completed()
        {
            (state.on_event)(event);
        }
        let mut msg = MSG::default();
        while !commands.stopped.load(Ordering::Acquire)
            && state.window_alive.get()
            && unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool()
        {
            if msg.message == WM_QUIT {
                state.window_alive.set(false);
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    // Stop the dedicated hook thread before tearing down the windows it posts to.
    drop(state.hotkey_hook.take());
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
            for &id in bindings.keys() {
                let _ = UnregisterHotKey(Some(hwnd), id);
            }
            let _ = DestroyWindow(hwnd);
        }
    }
    // The windows no longer reference state. Joining the encoder is now exclusive.
    state.image_encoder.shutdown();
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
    if unsafe { handle_shared_message(state, msg, wparam, lparam) } {
        return LRESULT(0);
    }
    match msg {
        WM_HOTKEY => {
            if let Some(hook) = state.hotkey_hook.as_ref() {
                hook.ensure_alive_after_hotkey();
            }
            let id = wparam.0 as i32;
            if state
                .hotkey_hook
                .as_ref()
                .is_none_or(|hook| hook.accept_native_hotkey(id, Instant::now()))
            {
                let _ = unsafe { AllowSetForegroundWindow(GetCurrentProcessId()) };
                (state.on_event)(event_for_native_hotkey(id));
            }
        }
        WM_APP_HOTKEY_FALLBACK => {
            let id = wparam.0 as i32;
            if state
                .hotkey_hook
                .as_ref()
                .is_none_or(|hook| hook.accept_fallback_hotkey(id, Instant::now()))
            {
                let _ = unsafe { AllowSetForegroundWindow(GetCurrentProcessId()) };
                (state.on_event)(event_for_fallback_hotkey(id));
            }
        }
        WM_APP_HOTKEY_HELPER_EXITED => {
            if let Some(hook) = state.hotkey_hook.as_ref() {
                hook.handle_helper_exit(wparam.0);
            }
        }
        WM_CLIPBOARDUPDATE => {
            let mut monitor = state.monitor.get();
            if monitor.mode != MonitorMode::Paused {
                monitor.mode = MonitorMode::Idle;
                state.monitor.set(monitor);
                unsafe { SetTimer(Some(hwnd), CLIPBOARD_TIMER_ID, CLIPBOARD_DEBOUNCE_MS, None) };
            }
        }
        WM_TIMER => {
            if wparam.0 == CLIPBOARD_TIMER_ID {
                let _ = unsafe { KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID) };
                if state.monitor.get().mode != MonitorMode::Paused {
                    handle_debounced_clipboard(hwnd, state);
                }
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
