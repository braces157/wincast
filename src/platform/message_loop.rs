use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Result, anyhow};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIBV5, CF_UNICODETEXT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_F24, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, FindWindowExW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE,
    KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetTimer, SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CLIPBOARDUPDATE, WM_DESTROY, WM_HOTKEY, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use crate::platform::icons::dibv5_to_png;
use crate::platform::window_host::system_uses_dark_mode;

pub const DEFAULT_TOGGLE_HOTKEY_ID: i32 = 1;
pub const WIN_TAP_HOTKEY_ID: i32 = 2;
const WM_APP_CMD: u32 = WM_APP + 1;
const CLIPBOARD_TIMER_ID: usize = 1;
const CLIPBOARD_DEBOUNCE_MS: u32 = 80;
const MAX_CLIPBOARD_RETRIES: u8 = 2;
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_CLIPBOARD_TEXT_BYTES: usize = 2 * 1024 * 1024;

static MESSAGE_WINDOW_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn clipboard_owner_hwnd() -> Option<HWND> {
    let raw = MESSAGE_WINDOW_HWND.load(Ordering::SeqCst);
    (raw != 0).then_some(HWND(raw as *mut c_void))
}

#[derive(Debug, Clone)]
pub enum PlatformEvent {
    ToggleLauncher,
    ShowLauncher,
    HotkeyTriggered { id: i32 },
    HotkeyError(String),
    ClipboardText { hash: String, text: String },
    ClipboardImage { hash: String, png_bytes: Vec<u8>, width: u32, height: u32 },
    TrayOpen,
    TraySettings,
    TrayQuit,
    ThemeChanged(bool),
}

#[derive(Debug, Clone)]
pub enum LoopCommand {
    RegisterHotkey { id: i32, modifiers: u32, vk: u32 },
    UnregisterHotkey { id: i32 },
    UpdateToggleHotkey { modifiers: u32, vk: u32, label: String },
    SetClipboardPaused(bool),
    Shutdown,
}

pub struct MessageLoopHandle {
    hwnd: Arc<AtomicIsize>,
    commands: Arc<Mutex<VecDeque<LoopCommand>>>,
}

impl MessageLoopHandle {
    pub fn start(on_event: impl Fn(PlatformEvent) + Send + Sync + 'static) -> Result<Self> {
        let on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync> = Arc::new(on_event);
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        let commands = Arc::new(Mutex::new(VecDeque::new()));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize>>();
        let (th_hwnd, th_cmds) = (Arc::clone(&hwnd_slot), Arc::clone(&commands));

        std::thread::Builder::new()
            .name("wincast-win32-loop".to_string())
            .spawn(move || run_loop(on_event, th_hwnd, th_cmds, ready_tx))?;

        let hwnd = ready_rx.recv().map_err(|_| anyhow!("Win32 loop exited before ready"))??;
        hwnd_slot.store(hwnd, Ordering::SeqCst);
        Ok(Self { hwnd: hwnd_slot, commands })
    }

    pub fn send(&self, cmd: LoopCommand) {
        if let Ok(mut queue) = self.commands.lock() {
            queue.push_back(cmd);
        }
        let raw = self.hwnd.load(Ordering::SeqCst);
        if raw != 0 {
            let _ = unsafe {
                PostMessageW(Some(HWND(raw as *mut c_void)), WM_APP_CMD, WPARAM(0), LPARAM(0))
            };
        }
    }
}

pub fn notify_existing_instance() -> bool {
    let msg = unsafe { RegisterWindowMessageW(w!("Wincast_Show")) };
    if msg == 0 {
        return false;
    }
    let Ok(hwnd) = (unsafe {
        FindWindowExW(Some(HWND_MESSAGE), None, w!("WincastMessageWindow"), PCWSTR::null())
    }) else {
        return false;
    };
    !hwnd.0.is_null() && unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)).is_ok() }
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
                exclude_monitor: RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                viewer_ignore: RegisterClipboardFormatW(w!("ClipboardViewerIgnore")),
                wincast_ignore: RegisterClipboardFormatW(w!("WincastIgnore")),
                can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                png: RegisterClipboardFormatW(w!("PNG")),
            }
        }
    }
}

struct LoopState {
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    commands: Arc<Mutex<VecDeque<LoopCommand>>>,
    show_msg: u32,
    formats: ClipFormats,
    registered_hotkeys: HashSet<i32>,
    current_toggle_hotkey: (u32, u32, String),
    clipboard_paused: bool,
    last_clipboard_seq: u32,
    clipboard_retry_count: u8,
}

fn run_loop(
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    hwnd_slot: Arc<AtomicIsize>,
    commands: Arc<Mutex<VecDeque<LoopCommand>>>,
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

    let default_mods = (MOD_ALT | MOD_NOREPEAT).0;
    let default_vk = u32::from(VK_SPACE.0);
    let show_msg = unsafe { RegisterWindowMessageW(w!("Wincast_Show")) };
    let mut state = Box::new(LoopState {
        on_event: Arc::clone(&on_event),
        commands,
        show_msg,
        formats: ClipFormats::register(),
        registered_hotkeys: HashSet::new(),
        current_toggle_hotkey: (default_mods, default_vk, "Alt+Space".into()),
        clipboard_paused: false,
        last_clipboard_seq: unsafe { GetClipboardSequenceNumber() },
        clipboard_retry_count: 0,
    });
    if unsafe {
        RegisterHotKey(Some(hwnd), DEFAULT_TOGGLE_HOTKEY_ID, HOT_KEY_MODIFIERS(default_mods), default_vk)
    }
    .is_ok()
    {
        state.registered_hotkeys.insert(DEFAULT_TOGGLE_HOTKEY_ID);
    }
    if unsafe {
        RegisterHotKey(Some(hwnd), WIN_TAP_HOTKEY_ID, MOD_NOREPEAT, u32::from(VK_F24.0))
    }
    .is_ok()
    {
        state.registered_hotkeys.insert(WIN_TAP_HOTKEY_ID);
    }
    let _ = unsafe { AddClipboardFormatListener(hwnd) };
    let state_ptr = Box::into_raw(state);
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize) };

    let _tray: Option<TrayIcon> = init_tray(Arc::clone(&on_event));
    MESSAGE_WINDOW_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    hwnd_slot.store(hwnd.0 as isize, Ordering::SeqCst);
    let _ = ready_tx.send(Ok(hwnd.0 as isize));

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
    }
    MESSAGE_WINDOW_HWND.store(0, Ordering::SeqCst);
    hwnd_slot.store(0, Ordering::SeqCst);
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
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| match event.id().as_ref() {
        "open" => on_event(PlatformEvent::TrayOpen),
        "settings" => on_event(PlatformEvent::TraySettings),
        "quit" => on_event(PlatformEvent::TrayQuit),
        _ => {}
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

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut LoopState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    if msg == state.show_msg && state.show_msg != 0 {
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        (state.on_event)(PlatformEvent::ShowLauncher);
        return LRESULT(0);
    }
    match msg {
        WM_HOTKEY => {
            let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
            let id = wparam.0 as i32;
            let ev = if id == DEFAULT_TOGGLE_HOTKEY_ID || id == WIN_TAP_HOTKEY_ID {
                PlatformEvent::ToggleLauncher
            } else {
                PlatformEvent::HotkeyTriggered { id }
            };
            (state.on_event)(ev);
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            if !state.clipboard_paused {
                state.clipboard_retry_count = 0;
                unsafe { SetTimer(Some(hwnd), CLIPBOARD_TIMER_ID, CLIPBOARD_DEBOUNCE_MS, None) };
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == CLIPBOARD_TIMER_ID {
                let _ = unsafe { KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID) };
                if !state.clipboard_paused {
                    handle_debounced_clipboard(hwnd, state);
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if lparam.0 != 0
                && unsafe { PCWSTR(lparam.0 as *const u16).to_string().ok() }.as_deref()
                    == Some("ImmersiveColorSet")
            {
                (state.on_event)(PlatformEvent::ThemeChanged(system_uses_dark_mode()));
            }
            LRESULT(0)
        }
        WM_APP_CMD => {
            handle_commands(hwnd, state);
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID);
                let _ = RemoveClipboardFormatListener(hwnd);
                for &id in &state.registered_hotkeys {
                    let _ = UnregisterHotKey(Some(hwnd), id);
                }
                state.registered_hotkeys.clear();
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle_commands(hwnd: HWND, state: &mut LoopState) {
    let pending: Vec<LoopCommand> = match state.commands.lock() {
        Ok(mut q) => q.drain(..).collect(),
        Err(_) => return,
    };
    for cmd in pending {
        match cmd {
            LoopCommand::RegisterHotkey { id, modifiers, vk } => unsafe {
                let _ = UnregisterHotKey(Some(hwnd), id);
                state.registered_hotkeys.remove(&id);
                if RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(modifiers), vk).is_ok() {
                    state.registered_hotkeys.insert(id);
                } else {
                    (state.on_event)(PlatformEvent::HotkeyError(format!(
                        "Could not register hotkey #{id} (already in use)"
                    )));
                }
            },
            LoopCommand::UnregisterHotkey { id } => {
                let _ = unsafe { UnregisterHotKey(Some(hwnd), id) };
                state.registered_hotkeys.remove(&id);
            }
            LoopCommand::UpdateToggleHotkey { modifiers, vk, label } => {
                let mods = modifiers | MOD_NOREPEAT.0;
                if state.current_toggle_hotkey.0 == mods
                    && state.current_toggle_hotkey.1 == vk
                    && state.registered_hotkeys.contains(&DEFAULT_TOGGLE_HOTKEY_ID)
                {
                    state.current_toggle_hotkey.2 = label;
                    continue;
                }
                let prev = state.current_toggle_hotkey.clone();
                let had_prev = state.registered_hotkeys.remove(&DEFAULT_TOGGLE_HOTKEY_ID);
                let _ = unsafe { UnregisterHotKey(Some(hwnd), DEFAULT_TOGGLE_HOTKEY_ID) };
                if unsafe {
                    RegisterHotKey(Some(hwnd), DEFAULT_TOGGLE_HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk)
                }
                .is_ok()
                {
                    state.registered_hotkeys.insert(DEFAULT_TOGGLE_HOTKEY_ID);
                    state.current_toggle_hotkey = (mods, vk, label);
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
                        state.registered_hotkeys.insert(DEFAULT_TOGGLE_HOTKEY_ID);
                    }
                    (state.on_event)(PlatformEvent::HotkeyError(format!(
                        "Could not register {label} (already in use by another app)"
                    )));
                }
            }
            LoopCommand::SetClipboardPaused(paused) => {
                state.clipboard_paused = paused;
                if paused {
                    let _ = unsafe { KillTimer(Some(hwnd), CLIPBOARD_TIMER_ID) };
                }
            }
            LoopCommand::Shutdown => {
                let _ = unsafe { DestroyWindow(hwnd) };
                return;
            }
        }
    }
}

enum ClipboardReadError {
    Busy,
}

enum RawClipboardData {
    Utf16Text(Vec<u8>),
    Png(Vec<u8>),
    DibV5(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardFormatChoice {
    Text,
    Png,
    DibV5,
}

fn choose_clipboard_format(
    has_text: bool,
    has_png: bool,
    has_dibv5: bool,
) -> Option<ClipboardFormatChoice> {
    if has_text {
        Some(ClipboardFormatChoice::Text)
    } else if has_png {
        Some(ClipboardFormatChoice::Png)
    } else if has_dibv5 {
        Some(ClipboardFormatChoice::DibV5)
    } else {
        None
    }
}

fn handle_debounced_clipboard(hwnd: HWND, state: &mut LoopState) {
    let seq = unsafe { GetClipboardSequenceNumber() };
    if seq != 0 && seq == state.last_clipboard_seq {
        return;
    }
    match snapshot_clipboard(hwnd, &state.formats) {
        Ok(raw_opt) => {
            state.last_clipboard_seq = seq;
            state.clipboard_retry_count = 0;
            if let Some(raw) = raw_opt {
                dispatch_clipboard_data(raw, Arc::clone(&state.on_event));
            }
        }
        Err(ClipboardReadError::Busy) => {
            if state.clipboard_retry_count < MAX_CLIPBOARD_RETRIES {
                state.clipboard_retry_count += 1;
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

    let has_text = is_format_present(CF_UNICODETEXT.0 as u32);
    let has_png = fmts.png != 0 && is_format_present(fmts.png);
    let has_dibv5 = is_format_present(CF_DIBV5.0 as u32);

    match choose_clipboard_format(has_text, has_png, has_dibv5) {
        Some(ClipboardFormatChoice::Text) => {
            if let Some(raw) =
                read_clipboard_bytes(CF_UNICODETEXT.0 as u32, MAX_CLIPBOARD_TEXT_BYTES)
            {
                return Ok(Some(RawClipboardData::Utf16Text(raw)));
            }
            if has_png
                && let Some(bytes) = read_clipboard_bytes(fmts.png, MAX_CLIPBOARD_IMAGE_BYTES)
            {
                return Ok(Some(RawClipboardData::Png(bytes)));
            }
            Ok(None)
        }
        Some(ClipboardFormatChoice::Png) => {
            Ok(read_clipboard_bytes(fmts.png, MAX_CLIPBOARD_IMAGE_BYTES).map(RawClipboardData::Png))
        }
        Some(ClipboardFormatChoice::DibV5) => Ok(
            read_clipboard_bytes(CF_DIBV5.0 as u32, MAX_CLIPBOARD_IMAGE_BYTES)
                .map(RawClipboardData::DibV5),
        ),
        None => Ok(None),
    }
}

fn dispatch_clipboard_data(
    raw: RawClipboardData,
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
) {
    match raw {
        RawClipboardData::Utf16Text(bytes) => {
            if let Some(ev) = decode_utf16_clipboard_text(&bytes) {
                on_event(ev);
            }
        }
        RawClipboardData::Png(bytes) => {
            let _ = std::thread::Builder::new().name("wincast-clip-png".into()).spawn(move || {
                if let Some((width, height)) = probe_png_dimensions(&bytes) {
                    let hash = blake3::hash(&bytes).to_hex().to_string();
                    on_event(PlatformEvent::ClipboardImage {
                        hash,
                        png_bytes: bytes,
                        width,
                        height,
                    });
                }
            });
        }
        RawClipboardData::DibV5(dib) => {
            let _ = std::thread::Builder::new().name("wincast-clip-dib".into()).spawn(move || {
                if let Some((png_bytes, width, height)) = dibv5_to_png(&dib) {
                    let hash = blake3::hash(&png_bytes).to_hex().to_string();
                    on_event(PlatformEvent::ClipboardImage { hash, png_bytes, width, height });
                }
            });
        }
    }
}

fn decode_utf16_clipboard_text(raw: &[u8]) -> Option<PlatformEvent> {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    let text = String::from_utf16_lossy(&units);
    if text.is_empty() {
        return None;
    }
    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    Some(PlatformEvent::ClipboardText { hash, text })
}

fn should_ignore_clipboard(fmts: &ClipFormats) -> bool {
    [fmts.exclude_monitor, fmts.viewer_ignore, fmts.wincast_ignore]
        .iter()
        .any(|&f| f != 0 && is_format_present(f))
        || (fmts.can_include_history != 0
            && is_format_present(fmts.can_include_history)
            && read_clipboard_bytes(fmts.can_include_history, 16).is_some_and(|b| {
                b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0
            }))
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

    #[test]
    fn prefers_text_over_synthesized_dibv5() {
        assert_eq!(
            choose_clipboard_format(true, false, true),
            Some(ClipboardFormatChoice::Text)
        );
        assert_eq!(
            choose_clipboard_format(true, true, true),
            Some(ClipboardFormatChoice::Text)
        );
        assert_eq!(
            choose_clipboard_format(false, true, true),
            Some(ClipboardFormatChoice::Png)
        );
        assert_eq!(
            choose_clipboard_format(false, false, true),
            Some(ClipboardFormatChoice::DibV5)
        );
        assert_eq!(choose_clipboard_format(false, false, false), None);
    }

    #[test]
    fn decodes_null_terminated_utf16_clipboard_text() {
        let wide: Vec<u16> = "hello\0ignored".encode_utf16().collect();
        let bytes: Vec<u8> = wide.into_iter().flat_map(u16::to_le_bytes).collect();
        match decode_utf16_clipboard_text(&bytes) {
            Some(PlatformEvent::ClipboardText { text, .. }) => assert_eq!(text, "hello"),
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(decode_utf16_clipboard_text(&[0, 0]).is_none());
    }
}
