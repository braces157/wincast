mod actions;
mod clipboard_persist;
mod icons;
mod navigation;
mod platform_events;
mod query;
#[cfg(all(test, feature = "software-renderer"))]
mod tests;

use crate::core::engine::{QueryWorker, SearchEngine};
use crate::core::settings::AppSettings;
use crate::core::storage::Storage;
use crate::core::types::{ActionItem, ResultItem, ViewMode};
use crate::extensions::ai_chat::{AiConfig, AiStreamHandle};
use crate::extensions::host::ExtensionHost;
use crate::indexer::FileIndexManager;
use crate::platform::icons::IconLoader;
use crate::platform::message_loop::MessageLoopHandle;
use crate::platform::window_host::{WindowHost, apply_tool_window_style};
use crate::providers::apps::AppsProvider;
use crate::providers::windows_open::OpenWindowsProvider;
use crate::{AppWindow, UiResultItem};
use slint::{ComponentHandle, Image, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use windows::Win32::System::Memory::{GetProcessHeap, HEAP_NONE, HeapCompact};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;

pub use actions::execute_selected_action;
pub(crate) use actions::{handle_outcome, quicklink_hotkey_id};
pub use clipboard_persist::{
    ClipboardPersistJob, ClipboardRuntime, spawn_clipboard_persist_worker,
};
pub(crate) use icons::{
    effective_scale_factor, physical_icon_px, rgba_to_image, rgba_to_image_sized,
};
pub use navigation::{
    enter_mode, handle_back, handle_copy_preview, handle_cycle_file_filter,
    handle_dispatch_key_chord, handle_escape, handle_pop_folder_scope, handle_query_changed,
    handle_tab, reset_to_root_state,
};
pub use platform_events::{handle_platform_event, maybe_refresh_clipboard_view};
pub use query::{apply_query_response, filter_actions, submit_query, sync_selection_ui};

pub struct SharedRuntime {
    pub storage: Arc<Mutex<Storage>>,
    pub settings: RwLock<AppSettings>,
    pub engine: Arc<SearchEngine>,
    pub host: Arc<WindowHost>,
    pub icons: Arc<IconLoader>,
    pub apps: Arc<AppsProvider>,
    pub open_windows: Arc<OpenWindowsProvider>,
    pub file_index: Arc<FileIndexManager>,
    pub ext_host: Arc<ExtensionHost>,
    pub ai_config: Arc<RwLock<AiConfig>>,
    pub ai_stream: Mutex<Option<AiStreamHandle>>,
    pub ai_stream_gen: AtomicU64,
    pub clip_tx: ClipboardRuntime,
    pub msg_loop: Mutex<Option<MessageLoopHandle>>,
    pub worker: Mutex<Option<QueryWorker>>,
}

pub struct UiState {
    pub mode: ViewMode,
    pub results: Vec<ResultItem>,
    pub result_model: Rc<VecModel<UiResultItem>>,
    pub dock_targets: Vec<(String, &'static str)>,
    pub selected_index: usize,
    pub current_gen: u64,
    pub results_generation: u64,
    launcher_session: u64,
    pub accept_responses: bool,
    pub all_actions: Vec<ActionItem>,
    pub toast_timer: Timer,
    pub settings_status_timer: Timer,
    pub clipboard_resume_timer: Timer,
    pub last_clear_confirm: Option<Instant>,
    pub pending_hotkey_error_toast: Option<String>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            mode: ViewMode::Root,
            results: Vec::new(),
            result_model: Rc::new(VecModel::default()),
            dock_targets: Vec::new(),
            selected_index: 0,
            current_gen: 0,
            results_generation: 0,
            launcher_session: 0,
            accept_responses: true,
            all_actions: Vec::new(),
            toast_timer: Timer::default(),
            settings_status_timer: Timer::default(),
            clipboard_resume_timer: Timer::default(),
            last_clear_confirm: None,
            pending_hotkey_error_toast: None,
        }
    }
}

impl UiState {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SharedRuntime {
    pub(crate) fn settings_snapshot(&self) -> AppSettings {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Gives idle memory back to Windows once the launcher has stayed hidden for a while. People often
/// reopen it right after hiding it, and the pages would then only have to be fetched again.
pub fn release_memory_when_idle(win: &AppWindow) {
    const IDLE: Duration = Duration::from_secs(10);
    thread_local! {
        static HIDES: Cell<u32> = const { Cell::new(0) };
    }
    let hide = HIDES.get().wrapping_add(1);
    HIDES.set(hide);
    let win = win.as_weak();
    Timer::single_shot(IDLE, move || {
        let still_hidden = win.upgrade().is_some_and(|win| !win.get_is_open());
        if !still_hidden || HIDES.get() != hide {
            return;
        }
        crate::with_ui_ctx(|rt, _, _| rt.icons.release_previews());
        crate::ui_bridge::release_symbols();
        // SAFETY: Compacting the process heap and emptying our own working set only hands
        // unused pages back. Failures are harmless.
        unsafe {
            if let Ok(heap) = GetProcessHeap() {
                let _ = HeapCompact(heap, HEAP_NONE);
            }
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }
    });
}

pub fn hide_immediately(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    cancel_ai_stream(rt);
    rt.icons.next_preview_gen();
    rt.host.set_logical_open(false);
    rt.host.set_pause_blur_hide(false);
    win.set_is_open(false);
    win.set_settings_open(false);
    win.set_action_panel_open(false);
    win.set_ai_streaming(false);
    win.set_preview_image(Image::default());
    win.set_has_preview_image(false);
    win.set_preview_loading(false);
    rt.host.hide_launcher();
    // Slint must know too. Its redraw timer retries at the monitor refresh rate until a
    // paint arrives, and Windows never paints a window hidden behind Slint's back.
    let _ = win.hide();
    apply_tool_window_style(rt.host.launcher_hwnd());
    let _ = rt.ext_host.reap_idle();
    crate::plugins::release_caches();
    release_memory_when_idle(win);
}

pub fn hide_and_release_ui(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    hide_immediately(rt, win);

    let reset_on_hide = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .reset_on_hide;
    if reset_on_hide {
        reset_to_root_state(rt, ui, win, false);
    }
}

pub fn is_simple_collapsed(rt: &Arc<SharedRuntime>, win: &AppWindow) -> bool {
    let simple = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .simple_mode;
    simple
        && !win.get_settings_open()
        && !win.get_ai_panel_active()
        && win.get_mode_label().is_empty()
        && win.get_query().is_empty()
}

pub fn sync_window_geometry_with_settings(
    rt: &Arc<SharedRuntime>,
    win: &AppWindow,
    settings: &AppSettings,
) {
    let is_root = win.get_mode_label().is_empty();
    let query_empty = win.get_query().is_empty();
    let settings_open = win.get_settings_open();
    let ai_panel_active = win.get_ai_panel_active();
    let (w, h, anchor_h) =
        settings.target_geometry(is_root, query_empty, settings_open, ai_panel_active);
    let target_w = w as f32;
    let target_h = h as f32;
    if win.get_window_width() != target_w {
        win.set_window_width(target_w);
    }
    if win.get_window_height() != target_h {
        win.set_window_height(target_h);
    }
    if rt.host.launcher_geometry() != (w, h, anchor_h) {
        rt.host.set_launcher_geometry(w, h, anchor_h);
    }
}

pub fn sync_window_geometry_for_window(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    let settings = rt.settings_snapshot();
    sync_window_geometry_with_settings(rt, win, &settings);
}

pub fn wake_launcher(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    let _ = rt.ext_host.reap_idle();
    {
        let mut state = ui.borrow_mut();
        state.launcher_session = state.launcher_session.wrapping_add(1);
    }
    win.set_is_loading(false);
    win.set_is_open(true);
    if !win.get_settings_open() {
        navigation::sync_mode_chrome(rt, ui, win);
    } else {
        sync_window_geometry_for_window(rt, win);
    }
    // Win32 first: it records the window to paste back into before ours takes the foreground.
    rt.host.show_launcher();
    let _ = win.show();
    apply_tool_window_style(rt.host.launcher_hwnd());
    win.window().request_redraw();
    let host = Arc::clone(&rt.host);
    Timer::single_shot(Duration::from_millis(250), move || {
        host.uncloak_if_open();
    });
    if !win.get_settings_open() {
        win.invoke_focus_and_select_all();
        if !is_simple_collapsed(rt, win) {
            submit_query(rt, ui, win, win.get_query().to_string());
        }
    }
    let deferred_err = ui.borrow_mut().pending_hotkey_error_toast.take();
    if let Some(msg) = deferred_err {
        let weak = win.as_weak();
        show_toast(ui, &weak, win, &msg, true);
    }
}

pub fn show_toast(
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    msg: &str,
    warning: bool,
) {
    win.set_toast_message(SharedString::from(msg));
    win.set_toast_is_warning(warning);
    win.set_toast_visible(true);
    let w_weak = win_weak.clone();
    ui.borrow()
        .toast_timer
        .start(TimerMode::SingleShot, Duration::from_secs(3), move || {
            if let Some(w) = w_weak.upgrade() {
                w.set_toast_visible(false);
            }
        });
}

pub(crate) fn cancel_ai_stream(rt: &Arc<SharedRuntime>) -> bool {
    rt.ai_stream_gen.fetch_add(1, Ordering::SeqCst);
    rt.ai_stream
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .map(|h| {
            h.cancel();
            true
        })
        .unwrap_or(false)
}
