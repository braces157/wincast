use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode, VecModel, Weak,
};
use windows::Win32::System::Memory::{GetProcessHeap, HEAP_NONE, HeapCompact};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::core::engine::{QueryResponse, QueryWorker, SearchEngine};
use crate::core::settings::{AppSettings, Keybinds, normalize_keybind};
use crate::core::storage::{Storage, expand_snippet};
use crate::core::types::{
    ActionItem, ClipboardFilter, ExecEnv, ExecOutcome, FileFilter, IconSource, PreviewContent,
    ResultItem, ViewMode,
};
use crate::core::{cleanup_files, section_for_provider};
use crate::extensions::ai_chat::{AiConfig, AiStreamHandle};
use crate::extensions::host::ExtensionHost;
use crate::indexer::FileIndexManager;
use crate::inspector::build_inspector_for_item;
use crate::platform::icons::{IconLoader, RgbaIcon, resample_rgba_lanczos3};
use crate::platform::message_loop::{LoopCommand, MessageLoopHandle, PlatformEvent};
use crate::platform::paste::{
    PasteResult, copy_files_to_clipboard, copy_image_to_clipboard, copy_text_to_clipboard,
    is_current_process_elevated, is_window_elevated, paste_files_to_window, paste_image_to_window,
    paste_text_to_window, read_clipboard_text,
};
use crate::platform::window_host::{WindowHost, set_dark_mode};
use crate::providers::apps::AppsProvider;
use crate::providers::files_search::shorten_home_path;
use crate::providers::quicklinks::{decode_quicklink_item_id, encode_quicklink_item_id};
use crate::providers::window_commands::execute_snap_by_id;
use crate::providers::windows_open::OpenWindowsProvider;
use crate::settings_ui::{
    close_settings_view, open_settings_tab, open_settings_view, start_assign_hotkey_for_item,
    start_set_alias_for_item,
};
use crate::ui_bridge::{
    apply_inspector_snapshot, clear_inspector_ui, handle_ai_clear_answer, refresh_favorites_dock,
    resolve_row_swatch, start_ai_canvas_stream, sync_action_target_header,
};
use crate::{AppWindow, UiActionItem, UiResultItem};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipboardCapture {
    Disabled,
    Capturing,
    PausedUntil(Instant),
}

impl ClipboardCapture {
    fn configure(self, enabled: bool) -> Self {
        match (enabled, self) {
            (false, _) => Self::Disabled,
            (true, Self::Disabled) => Self::Capturing,
            (true, state) => state,
        }
    }
}

// main constructs SharedRuntime with the handle returned by spawn_clipboard_persist_worker.
pub struct ClipboardRuntime {
    tx: mpsc::SyncSender<ClipboardPersistJob>,
    capture: Mutex<ClipboardCapture>,
}

impl SharedRuntime {
    fn update_capture(
        &self,
        change: impl FnOnce(ClipboardCapture) -> ClipboardCapture,
    ) -> ClipboardCapture {
        let next = {
            let mut state = self
                .clip_tx
                .capture
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let next = change(*state);
            if *state == next {
                return next;
            }
            *state = next;
            next
        };
        if let Some(h) = self
            .msg_loop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            h.send(LoopCommand::SetClipboardPaused(
                next != ClipboardCapture::Capturing,
            ));
        }
        next
    }

    pub(crate) fn configure_clipboard_capture(&self, enabled: bool) {
        self.update_capture(|state| state.configure(enabled));
    }
}

impl ClipboardRuntime {
    fn try_send(
        &self,
        job: ClipboardPersistJob,
    ) -> Result<(), mpsc::TrySendError<ClipboardPersistJob>> {
        if matches!(job, ClipboardPersistJob::CleanupAndVacuum(_))
            || *self.capture.lock().unwrap_or_else(|e| e.into_inner())
                == ClipboardCapture::Capturing
        {
            self.tx.try_send(job)?;
        }
        Ok(())
    }
}

pub enum ClipboardPersistJob {
    Text {
        text: String,
        source_app: Option<String>,
        limit: usize,
    },
    Image {
        hash: String,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        source_app: Option<String>,
        limit: usize,
        max_image_mb: u32,
    },
    Files {
        hash: String,
        paths: Vec<PathBuf>,
        source_app: Option<String>,
        limit: usize,
    },
    CleanupAndVacuum(Vec<String>),
}

pub fn spawn_clipboard_persist_worker(
    storage: Arc<Mutex<Storage>>,
    data_dir: PathBuf,
) -> ClipboardRuntime {
    let (tx, rx) = mpsc::sync_channel::<ClipboardPersistJob>(32);
    let _ = std::thread::Builder::new()
        .name("wincast-clip-persist".to_string())
        .spawn(move || {
            let mut tmp_seq: u64 = 0;
            while let Ok(job) = rx.recv() {
                match job {
                    ClipboardPersistJob::Text {
                        text,
                        source_app,
                        limit,
                    } => {
                        let saved = {
                            let guard = storage.lock().unwrap_or_else(|e| e.into_inner());
                            guard.upsert_clipboard_text_with_source(
                                &text,
                                source_app.as_deref(),
                                limit,
                            )
                        };
                        if let Ok((_, pruned)) = saved {
                            cleanup_files(&pruned);
                            let _ = slint::invoke_from_event_loop(|| {
                                crate::with_ui_ctx(|rt, ui, weak| {
                                    if let Some(win) = weak.upgrade() {
                                        maybe_refresh_clipboard_view(rt, ui, &win);
                                    }
                                });
                            });
                        }
                    }
                    ClipboardPersistJob::Image {
                        hash,
                        png_bytes,
                        width,
                        height,
                        source_app,
                        limit,
                        max_image_mb,
                    } => {
                        let dir = data_dir.join("clipboard");
                        if std::fs::create_dir_all(&dir).is_err() {
                            continue;
                        }
                        let path = dir.join(format!("{hash}.png"));
                        let mut created_new = false;
                        let write_ok = if path.exists() {
                            true
                        } else {
                            tmp_seq = tmp_seq.wrapping_add(1);
                            let tmp =
                                dir.join(format!("{hash}.{}.{tmp_seq}.tmp", std::process::id()));
                            if std::fs::write(&tmp, &png_bytes).is_ok() {
                                if std::fs::rename(&tmp, &path).is_ok() {
                                    created_new = true;
                                    true
                                } else {
                                    let _ = std::fs::remove_file(&tmp);
                                    path.exists()
                                }
                            } else {
                                let _ = std::fs::remove_file(&tmp);
                                false
                            }
                        };
                        if !write_ok {
                            continue;
                        }
                        let (saved, budget_pruned) = {
                            let guard = storage.lock().unwrap_or_else(|e| e.into_inner());
                            let res = guard.upsert_clipboard_image_with_source(
                                &hash,
                                &path.to_string_lossy(),
                                &format!("Image {width}x{height}"),
                                source_app.as_deref(),
                                limit,
                            );
                            let budget = if res.is_ok() {
                                let max_bytes = u64::from(max_image_mb) * 1024 * 1024;
                                guard
                                    .prune_clipboard_images_to_budget(max_bytes)
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            (res, budget)
                        };
                        match saved {
                            Ok((_, pruned)) => {
                                cleanup_files(&pruned);
                                cleanup_files(&budget_pruned);
                                let _ = slint::invoke_from_event_loop(|| {
                                    crate::with_ui_ctx(|rt, ui, weak| {
                                        if let Some(win) = weak.upgrade() {
                                            maybe_refresh_clipboard_view(rt, ui, &win);
                                        }
                                    });
                                });
                            }
                            Err(_) if created_new => {
                                let _ = std::fs::remove_file(&path);
                            }
                            Err(_) => {}
                        }
                    }
                    ClipboardPersistJob::Files {
                        hash,
                        paths,
                        source_app,
                        limit,
                    } => {
                        let saved = {
                            let guard = storage.lock().unwrap_or_else(|e| e.into_inner());
                            guard.upsert_clipboard_files_with_source(
                                &hash,
                                &paths,
                                source_app.as_deref(),
                                limit,
                            )
                        };
                        if let Ok((_, pruned)) = saved {
                            cleanup_files(&pruned);
                            let _ = slint::invoke_from_event_loop(|| {
                                crate::with_ui_ctx(|rt, ui, weak| {
                                    if let Some(win) = weak.upgrade() {
                                        maybe_refresh_clipboard_view(rt, ui, &win);
                                    }
                                });
                            });
                        }
                    }
                    ClipboardPersistJob::CleanupAndVacuum(removed) => {
                        cleanup_files(&removed);
                        if let Ok(guard) = storage.lock() {
                            let _ = guard.reclaim_space();
                        }
                    }
                }
            }
        });
    ClipboardRuntime {
        tx,
        capture: Mutex::new(ClipboardCapture::Capturing),
    }
}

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

static LAST_WS_TRIM_SECS: AtomicU64 = AtomicU64::new(0);

fn trim_working_set_throttled() {
    const WS_TRIM_INTERVAL_SECS: u64 = 30;
    let now = crate::core::now_epoch_secs().max(0) as u64;
    let last = LAST_WS_TRIM_SECS.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < WS_TRIM_INTERVAL_SECS {
        return;
    }
    if LAST_WS_TRIM_SECS
        .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    // SAFETY: Compacting the process heap and emptying our own working set after the
    // launcher is hidden releases idle UI pages back to Windows. Failures are harmless.
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, HEAP_NONE);
        }
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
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
    let _ = rt.ext_host.reap_idle();
    trim_working_set_throttled();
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
    let settings = rt.settings.read().unwrap_or_else(|e| e.into_inner());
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
        sync_mode_chrome(rt, ui, win);
    } else {
        sync_window_geometry_for_window(rt, win);
    }
    rt.host.show_launcher();
    win.window().request_redraw();
    let rt_fallback = Arc::clone(rt);
    Timer::single_shot(Duration::from_millis(250), move || {
        rt_fallback.host.uncloak_if_open();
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

pub fn handle_query_changed(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    raw: String,
) {
    if ui.borrow().mode.is_root()
        && let Some((new_mode, stripped)) = SearchEngine::detect_prefix_switch(&raw)
    {
        enter_mode(rt, ui, win, new_mode, stripped);
        return;
    }
    if is_simple_collapsed(rt, win) {
        win.set_action_panel_open(false);
    }
    sync_window_geometry_for_window(rt, win);
    submit_query(rt, ui, win, raw);
}

pub fn enter_mode(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    new_mode: ViewMode,
    initial_query: String,
) {
    if matches!(new_mode, ViewMode::Settings) {
        open_settings_view(rt, win);
        return;
    }
    let leaving_files = !matches!(new_mode, ViewMode::Files);
    let leaving_clip = !matches!(new_mode, ViewMode::Clipboard);
    if leaving_files || leaving_clip {
        rt.engine.update_prefs(|p| {
            if leaving_files {
                p.folder_scope = None;
                p.file_filter = FileFilter::All;
            }
            if leaving_clip {
                p.clipboard_filter = ClipboardFilter::All;
            }
        });
    }
    if !matches!(new_mode, ViewMode::AiChat) {
        handle_ai_clear_answer(rt, win);
    }
    ui.borrow_mut().mode = new_mode;
    win.set_query(SharedString::from(initial_query.as_str()));
    sync_mode_chrome(rt, ui, win);
    submit_query(rt, ui, win, initial_query);
    win.invoke_focus_input();
}

pub fn reset_to_root_state(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    requery: bool,
) {
    rt.icons.next_preview_gen();
    rt.engine.update_prefs(|p| {
        p.folder_scope = None;
        p.file_filter = FileFilter::All;
        p.clipboard_filter = ClipboardFilter::All;
    });
    handle_ai_clear_answer(rt, win);
    ui.borrow_mut().mode = ViewMode::Root;
    win.set_query(SharedString::new());
    sync_mode_chrome(rt, ui, win);
    if !requery || is_simple_collapsed(rt, win) {
        let mut st = ui.borrow_mut();
        if !requery {
            st.accept_responses = false;
        }
        st.results.clear();
        st.selected_index = 0;
        st.all_actions.clear();
        st.result_model.set_vec(Vec::new());
        win.set_results(ModelRc::from(st.result_model.clone()));
        win.set_selected_index(0);
        win.set_is_loading(false);
        win.set_breadcrumb_text(SharedString::new());
        win.set_actions(ModelRc::default());
        clear_inspector_ui(win);
    } else if requery {
        submit_query(rt, ui, win, String::new());
    }
}

fn sync_mode_chrome(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    let mode = ui.borrow().mode.clone();
    let prefs = rt.engine.prefs();
    win.set_mode_label(SharedString::from(mode.label()));
    win.set_placeholder_text(SharedString::from(mode.placeholder()));
    win.set_is_split_mode(mode.is_split_mode());
    win.set_show_file_filter(matches!(mode, ViewMode::Files));
    win.set_file_filter_label(SharedString::from(prefs.file_filter.label()));
    win.set_clipboard_filter(prefs.clipboard_filter.as_index());
    let scope_label = if matches!(mode, ViewMode::Files) {
        prefs
            .folder_scope
            .as_deref()
            .map(|p| shorten_home_path(&p.to_string_lossy()))
            .unwrap_or_default()
    } else {
        String::new()
    };
    win.set_folder_scope_label(SharedString::from(scope_label));
    if !mode.is_split_mode() && !mode.is_root() {
        clear_inspector_ui(win);
    }
    sync_window_geometry_for_window(rt, win);
}

pub fn submit_query(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    raw: String,
) {
    let mode = ui.borrow().mode.clone();
    let guard = rt.worker.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(worker) = guard.as_ref() {
        let mut st = ui.borrow_mut();
        st.current_gen = worker.submit(raw, mode);
        st.accept_responses = true;
        win.set_is_loading(true);
    }
}

pub fn apply_query_response(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    resp: QueryResponse,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    let expected_gen = resp.generation;
    let pending: Vec<PendingIconJob>;
    {
        let mut st = ui.borrow_mut();
        if !st.accept_responses || resp.generation < st.current_gen {
            return;
        }
        st.results = resp.results;
        st.selected_index = 0;

        let settings = rt.settings.read().unwrap_or_else(|e| e.into_inner());
        if settings.simple_mode
            && resp.mode.is_root()
            && resp.is_empty_query
            && win.get_query().is_empty()
        {
            st.results.clear();
            st.selected_index = 0;
            st.all_actions.clear();
            st.result_model.set_vec(Vec::new());
            win.set_results(ModelRc::from(st.result_model.clone()));
            win.set_selected_index(0);
            win.set_is_loading(false);
            win.set_mode_label(SharedString::from(resp.mode.label()));
            win.set_placeholder_text(SharedString::from(resp.mode.placeholder()));
            win.set_is_split_mode(false);
            win.set_show_file_filter(false);
            win.set_breadcrumb_text(SharedString::new());
            win.set_actions(ModelRc::default());
            win.set_primary_action_label(SharedString::from("Open"));
            clear_inspector_ui(&win);
            drop(st);
            sync_window_geometry_with_settings(rt, &win, &settings);
            return;
        }
        let dpr = effective_scale_factor(rt, &win);
        let row_icon_px = physical_icon_px(if settings.compact_density { 24.0 } else { 28.0 }, dpr);
        let row_thumb_px =
            physical_icon_px(if settings.compact_density { 20.0 } else { 24.0 }, dpr);
        let mut rows = Vec::with_capacity(st.results.len());
        let mut icon_jobs = Vec::new();
        let mut last_sec = "";
        let mut section_count_before: i32 = 0;
        for (idx, item) in st.results.iter().enumerate() {
            let (icon, has_icon, icon_text) = resolve_icon(
                rt,
                &item.icon,
                idx,
                &item.id,
                row_icon_px,
                row_thumb_px,
                &mut icon_jobs,
            );
            let sec = if resp.mode.is_root() {
                if idx < resp.favorite_count {
                    "Favorites"
                } else if idx < resp.favorite_count + resp.suggestion_count {
                    "Suggestions"
                } else if !resp.is_empty_query {
                    match item.provider_id {
                        "calculator" => "Calculator",
                        "files" => "Files",
                        _ => "Results",
                    }
                } else {
                    section_for_provider(item.provider_id, &item.badge)
                }
            } else {
                section_for_provider(item.provider_id, &item.badge)
            };
            let section = if sec != last_sec {
                last_sec = sec;
                sec
            } else {
                ""
            };
            let is_favorite = settings.is_favorite(&item.id);
            let alias = settings
                .aliases
                .get(&item.id)
                .map(String::as_str)
                .unwrap_or("");
            let (swatch_color, has_swatch) = resolve_row_swatch(item);
            let display_title = if item.provider_id == "calculator" {
                crate::inspector::format_value_with_commas(&item.title)
            } else {
                item.title.clone()
            };
            rows.push(UiResultItem {
                id: item.id.as_str().into(),
                title: display_title.as_str().into(),
                subtitle: item.subtitle.as_str().into(),
                badge: item.badge.as_str().into(),
                section: section.into(),
                section_count_before,
                icon,
                has_icon,
                icon_text,
                provider_id: item.provider_id.into(),
                is_calculator: item.provider_id == "calculator",
                is_favorite,
                alias: alias.into(),
                swatch_color,
                has_swatch,
            });
            if !section.is_empty() {
                section_count_before += 1;
            }
        }
        let result_count = rows.len();
        st.result_model.set_vec(rows);
        win.set_results(ModelRc::from(st.result_model.clone()));
        win.set_selected_index(0);
        win.set_is_loading(false);
        win.set_mode_label(SharedString::from(resp.mode.label()));
        win.set_placeholder_text(SharedString::from(resp.mode.placeholder()));
        win.set_is_split_mode(resp.mode.is_split_mode());
        win.set_show_file_filter(matches!(resp.mode, ViewMode::Files));
        let crumb = if matches!(resp.mode, ViewMode::AiChat) {
            String::new()
        } else if matches!(resp.mode, ViewMode::Clipboard) {
            if result_count == 1 {
                "· 1 item".into()
            } else {
                format!("· {result_count} items")
            }
        } else if matches!(resp.mode, ViewMode::KillProcess) {
            if result_count == 1 {
                "· 1 process".into()
            } else {
                format!("· {result_count} processes")
            }
        } else if matches!(resp.mode, ViewMode::SmartPaste) {
            if result_count == 1 {
                "· 1 transform".into()
            } else {
                format!("· {result_count} transforms")
            }
        } else if !resp.is_empty_query && result_count > 0 {
            if result_count == 1 {
                "· 1 result".into()
            } else {
                format!("· {result_count} results")
            }
        } else {
            String::new()
        };
        win.set_breadcrumb_text(SharedString::from(crumb));
        pending = icon_jobs;
    }

    if resp.mode.is_root() && resp.is_empty_query {
        refresh_favorites_dock(rt, ui, &win, win_weak);
    }
    sync_window_geometry_for_window(rt, &win);

    for job in pending {
        let w_weak = win_weak.clone();
        match job {
            PendingIconJob::Shell {
                row_idx,
                key,
                expected_id,
            } => {
                rt.icons.request(
                    key,
                    Box::new(move |maybe_rgba| {
                        let Some(rgba) = maybe_rgba else { return };
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::with_ui_ctx(|rt_ctx, ui_ctx, _| {
                                if ui_ctx.borrow().current_gen != expected_gen {
                                    return;
                                }
                                let Some(w) = w_weak.upgrade() else { return };
                                let dpr = effective_scale_factor(rt_ctx, &w);
                                let compact = rt_ctx
                                    .settings
                                    .read()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .compact_density;
                                let row_px =
                                    physical_icon_px(if compact { 24.0 } else { 28.0 }, dpr);
                                let row_img = rgba_to_image_sized(&rgba, row_px);
                                let model = w.get_results();
                                if let Some(mut row) = model.row_data(row_idx)
                                    && row.id.as_str() == expected_id
                                {
                                    row.icon = row_img.clone();
                                    row.has_icon = true;
                                    model.set_row_data(row_idx, row);
                                }
                                if ui_ctx.borrow().selected_index == row_idx {
                                    let hero_px = physical_icon_px(48.0, dpr);
                                    w.set_preview_icon(rgba_to_image_sized(&rgba, hero_px));
                                    w.set_preview_has_icon(true);
                                    if w.get_action_panel_open() {
                                        let target_px = physical_icon_px(28.0, dpr);
                                        let target_img = if target_px == row_px {
                                            row_img
                                        } else {
                                            rgba_to_image_sized(&rgba, target_px)
                                        };
                                        w.set_action_target_icon(target_img);
                                        w.set_action_target_has_icon(true);
                                    }
                                }
                            });
                        });
                    }),
                );
            }
            PendingIconJob::PngThumb {
                row_idx,
                path,
                expected_id,
            } => {
                rt.icons.request_png_thumb(
                    path,
                    Box::new(move |maybe_rgba| {
                        let Some(rgba) = maybe_rgba else { return };
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::with_ui_ctx(|rt_ctx, ui_ctx, _| {
                                if ui_ctx.borrow().current_gen != expected_gen {
                                    return;
                                }
                                let Some(w) = w_weak.upgrade() else { return };
                                let dpr = effective_scale_factor(rt_ctx, &w);
                                let compact = rt_ctx
                                    .settings
                                    .read()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .compact_density;
                                let thumb_px =
                                    physical_icon_px(if compact { 20.0 } else { 24.0 }, dpr);
                                let model = w.get_results();
                                if let Some(mut row) = model.row_data(row_idx)
                                    && row.id.as_str() == expected_id
                                {
                                    row.icon = rgba_to_image_sized(&rgba, thumb_px);
                                    row.has_icon = true;
                                    model.set_row_data(row_idx, row);
                                }
                                if ui_ctx.borrow().selected_index == row_idx
                                    && w.get_action_panel_open()
                                {
                                    let target_px = physical_icon_px(28.0, dpr);
                                    w.set_action_target_icon(rgba_to_image_sized(&rgba, target_px));
                                    w.set_action_target_has_icon(true);
                                }
                            });
                        });
                    }),
                );
            }
        }
    }

    sync_selection_ui(rt, ui, &win);
}

fn apply_custom_keybinds(kb: &Keybinds, actions: &[ActionItem]) -> Vec<ActionItem> {
    actions
        .iter()
        .cloned()
        .map(|mut a| {
            if let Some(custom) = kb.shortcut_for_action(&a.id) {
                a.shortcut = custom.to_string();
            }
            a
        })
        .collect()
}

fn supports_pin_and_hotkey(item: &ResultItem) -> bool {
    matches!(
        item.provider_id,
        "apps" | "system_commands" | "window_commands" | "quicklinks"
    ) && !matches!(item.id.as_str(), "ql:manage" | "snip:manage")
}

pub fn sync_selection_ui(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    let settings = rt.settings.read().unwrap_or_else(|e| e.into_inner());
    let (mode, item_opt, resolved_actions) = {
        let mut st = ui.borrow_mut();
        let item_opt = st.results.get(st.selected_index).cloned();
        let resolved = if let Some(ref item) = item_opt {
            let mut base = item.actions.clone();
            if supports_pin_and_hotkey(item) {
                let fav_title = if settings.is_favorite(&item.id) {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                };
                if !base.iter().any(|a| a.id == "toggle_favorite") {
                    base.push(ActionItem::new("toggle_favorite", fav_title, "Ctrl+D"));
                }
                if !base.iter().any(|a| a.id == "assign_hotkey") {
                    base.push(ActionItem::new(
                        "assign_hotkey",
                        "Assign Global Hotkey",
                        "Ctrl+H",
                    ));
                }
                if !base.iter().any(|a| a.id == "set_alias") {
                    base.push(ActionItem::new("set_alias", "Set Custom Alias", ""));
                }
            }
            let r = apply_custom_keybinds(&settings.keybinds, &base);
            st.all_actions = r.clone();
            r
        } else {
            st.all_actions.clear();
            Vec::new()
        };
        (st.mode.clone(), item_opt, resolved)
    };

    let Some(item) = item_opt else {
        rt.icons.next_preview_gen();
        win.set_actions(ModelRc::default());
        win.set_primary_action_label(SharedString::from("Open"));
        win.set_action_target_title(SharedString::new());
        win.set_action_target_subtitle(SharedString::new());
        clear_inspector_ui(win);
        return;
    };

    let primary = resolved_actions
        .first()
        .map(|a| a.title.as_str())
        .unwrap_or("Open");
    win.set_primary_action_label(SharedString::from(primary));
    set_actions_model(win, &resolved_actions, "");
    sync_action_target_header(rt, win, &item);

    let wants_inspector = !win.get_settings_open()
        && (mode.is_split_mode()
            || win.get_is_split_mode()
            || (mode.is_root() && settings.show_root_preview && !settings.simple_mode));
    if !wants_inspector {
        rt.icons.next_preview_gen();
        clear_inspector_ui(win);
        return;
    }

    let snap = build_inspector_for_item(rt, &item, &settings);
    apply_inspector_snapshot(rt, win, &snap);
    if item.provider_id == "smart_paste"
        && item.id == crate::providers::smart_paste::ITEM_TRANSLATE_FAST
        && snap.loading
        && !snap.text.trim().is_empty()
    {
        schedule_smart_paste_translate_preview(rt, win, snap.text);
    }
}

fn schedule_smart_paste_translate_preview(
    rt: &Arc<SharedRuntime>,
    win: &AppWindow,
    source: String,
) {
    let preview_gen = rt.icons.next_preview_gen();
    let rt_icons = Arc::clone(&rt.icons);
    let w_weak = win.as_weak();
    let src_len = source.chars().count();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        if !rt_icons.is_preview_gen_current(preview_gen) {
            return;
        }
        let outcome = crate::providers::smart_paste::translate_to_english_cached(&source);
        let _ = slint::invoke_from_event_loop(move || {
            if !rt_icons.is_preview_gen_current(preview_gen) {
                return;
            }
            let Some(w) = w_weak.upgrade() else { return };
            w.set_preview_loading(false);
            match outcome {
                Ok(res) => {
                    let out_len = res.translated.chars().count();
                    w.set_preview_text(SharedString::from(res.translated.as_str()));
                    w.set_preview_copyable(true);
                    let meta = vec![
                        crate::UiMetaRow {
                            label: "Detected".into(),
                            value: res.detected_lang_name.into(),
                        },
                        crate::UiMetaRow {
                            label: "Engine".into(),
                            value: "Google Translate".into(),
                        },
                        crate::UiMetaRow {
                            label: "Length".into(),
                            value: format!("{src_len} → {out_len} chars").into(),
                        },
                    ];
                    w.set_preview_meta(ModelRc::new(VecModel::from(meta)));
                }
                Err(err) => {
                    let meta = vec![
                        crate::UiMetaRow {
                            label: "Engine".into(),
                            value: "Google Translate".into(),
                        },
                        crate::UiMetaRow {
                            label: "Status".into(),
                            value: format!("Error: {err}").into(),
                        },
                    ];
                    w.set_preview_meta(ModelRc::new(VecModel::from(meta)));
                }
            }
        });
    });
}

pub fn filter_actions(ui: &Rc<RefCell<UiState>>, win: &AppWindow, filter: &str) {
    set_actions_model(win, &ui.borrow().all_actions, filter);
    win.set_selected_action_index(0);
}

fn set_actions_model(win: &AppWindow, actions: &[ActionItem], filter: &str) {
    let q = filter.trim().to_lowercase();
    let rows: Vec<UiActionItem> = actions
        .iter()
        .filter(|a| {
            q.is_empty() || a.title.to_lowercase().contains(&q) || a.id.to_lowercase().contains(&q)
        })
        .map(|a| UiActionItem {
            id: a.id.as_str().into(),
            title: a.title.as_str().into(),
            shortcut: a.shortcut.as_str().into(),
            destructive: a.destructive,
        })
        .collect();
    win.set_actions(ModelRc::new(VecModel::from(rows)));
}

#[derive(Clone, Copy)]
struct PasteTarget {
    hwnd: isize,
    session: u64,
}

impl PasteTarget {
    fn new(ui: &RefCell<UiState>, hwnd: isize) -> Self {
        Self {
            hwnd,
            session: ui.borrow().launcher_session,
        }
    }

    fn is_current(self, session: u64, open: bool, hwnd: isize) -> bool {
        open && self.session == session && self.hwnd != 0 && self.hwnd == hwnd
    }
}

fn complete_slow_action(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    weak: &Weak<AppWindow>,
    win: &AppWindow,
    target: PasteTarget,
    outcome: ExecOutcome,
) {
    if matches!(
        &outcome,
        ExecOutcome::PasteText(_) | ExecOutcome::PasteImage(_) | ExecOutcome::PasteFiles(_)
    ) && !target.is_current(
        ui.borrow().launcher_session,
        win.get_is_open() && rt.host.is_logical_open(),
        rt.host.previous_hwnd(),
    ) {
        return;
    }
    handle_outcome_at(rt, ui, weak, win, outcome, target.hwnd);
}

fn is_slow_command(provider_id: &str, item_id: &str) -> bool {
    provider_id == "scripts"
        || provider_id == "kill_process"
        || provider_id == "smart_paste"
        || matches!(
            item_id,
            "sys:refresh_apps"
                | "sys:empty_recycle_bin"
                | "sys:restart_explorer"
                | "files:action:rebuild"
                | "files:action:enable_ntfs"
                | "files:action:disable_ntfs"
        )
}

// Older bindings stored only the database id. Never persist the query argument.
pub(crate) fn quicklink_hotkey_id(id: &str) -> String {
    encode_quicklink_item_id(decode_quicklink_item_id(id).unwrap_or(id))
}

pub fn execute_selected_action(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    action_override: Option<String>,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    if is_simple_collapsed(rt, &win) {
        return;
    }
    let (item, action_id) = {
        let st = ui.borrow();
        let Some(item) = st.results.get(st.selected_index).cloned() else {
            return;
        };
        let act = action_override
            .or_else(|| item.actions.first().map(|a| a.id.clone()))
            .unwrap_or_else(|| "default".to_string());
        (item, act)
    };
    win.set_action_panel_open(false);
    win.set_action_filter(SharedString::new());

    if action_id == "toggle_favorite" {
        let added = {
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let added = next.toggle_favorite(&item.id);
            let saved = {
                let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                next.save(&storage)
            };
            if saved.is_ok() {
                *rt.settings.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
                rt.engine
                    .update_prefs(|p| p.favorites = next.favorites.clone());
            }
            added
        };
        let msg = if added {
            format!("Pinned {} to Favorites", item.title)
        } else {
            format!("Removed {} from Favorites", item.title)
        };
        show_toast(ui, win_weak, &win, &msg, false);
        submit_query(rt, ui, &win, win.get_query().to_string());
        return;
    }

    if action_id == "assign_hotkey" {
        let (target_type, target_id) = match item.provider_id {
            "apps" => ("app", item.id.as_str()),
            "window_commands" => ("window", item.id.as_str()),
            "system_commands" => ("command", item.id.as_str()),
            "quicklinks" => {
                if let Some(sn) = item.id.strip_prefix("snippet:") {
                    ("snippet", sn)
                } else {
                    let id = quicklink_hotkey_id(&item.id);
                    start_assign_hotkey_for_item(rt, &win, "quicklink", &id, &item.title);
                    return;
                }
            }
            _ => ("command", item.id.as_str()),
        };
        start_assign_hotkey_for_item(rt, &win, target_type, target_id, &item.title);
        return;
    }

    if action_id == "set_alias" {
        start_set_alias_for_item(rt, &win, &item.id, &item.title);
        return;
    }

    let env = ExecEnv::new(
        rt.host.previous_hwnd(),
        Arc::clone(&rt.storage),
        Storage::data_dir(),
    )
    .with_target_monitor(rt.host.active_monitor());

    if is_slow_command(item.provider_id, &item.id) {
        let target = PasteTarget::new(ui, env.previous_hwnd);
        win.set_is_loading(true);
        let rt_bg = Arc::clone(rt);
        let provider_id = item.provider_id;
        let item_id = item.id;
        let w_bg = win_weak.clone();
        std::thread::spawn(move || {
            let res = rt_bg
                .engine
                .execute(provider_id, &item_id, &action_id, &env);
            let _ = slint::invoke_from_event_loop(move || {
                crate::with_ui_ctx(|rt_ui, ui_ctx, _| {
                    let Some(win_up) = w_bg.upgrade() else { return };
                    if ui_ctx.borrow().launcher_session != target.session || !win_up.get_is_open() {
                        return;
                    }
                    win_up.set_is_loading(false);
                    match res {
                        Ok(outcome) => {
                            complete_slow_action(rt_ui, ui_ctx, &w_bg, &win_up, target, outcome)
                        }
                        Err(err) => {
                            show_toast(ui_ctx, &w_bg, &win_up, &format!("Error: {err}"), true)
                        }
                    }
                });
            });
        });
        return;
    }

    match rt
        .engine
        .execute(item.provider_id, &item.id, &action_id, &env)
    {
        Ok(outcome) => handle_outcome(rt, ui, win_weak, &win, outcome),
        Err(err) => show_toast(ui, win_weak, &win, &format!("Error: {err}"), true),
    }
}

fn set_clipboard_pause(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    weak: &Weak<AppWindow>,
    win: &AppWindow,
    minutes: u32,
) {
    ui.borrow().clipboard_resume_timer.stop();
    let duration = Duration::from_secs(u64::from(minutes) * 60);
    let deadline = Instant::now() + duration;
    let state = rt.update_capture(|state| match (state, minutes) {
        (ClipboardCapture::Disabled, _) => ClipboardCapture::Disabled,
        (_, 0) => ClipboardCapture::Capturing,
        _ => ClipboardCapture::PausedUntil(deadline),
    });
    match state {
        ClipboardCapture::Disabled => {
            show_toast(ui, weak, win, "Clipboard history is disabled", true)
        }
        ClipboardCapture::Capturing => {
            show_toast(ui, weak, win, "Clipboard history resumed", false)
        }
        ClipboardCapture::PausedUntil(_) => {
            let rt = Arc::clone(rt);
            ui.borrow()
                .clipboard_resume_timer
                .start(TimerMode::SingleShot, duration, move || {
                    let mut resumed = false;
                    rt.update_capture(|current| {
                        if current == ClipboardCapture::PausedUntil(deadline) {
                            resumed = true;
                            ClipboardCapture::Capturing
                        } else {
                            current
                        }
                    });
                    if resumed {
                        crate::with_ui_ctx(|_, ui, weak| {
                            if let Some(win) = weak.upgrade() {
                                show_toast(ui, weak, &win, "Clipboard history resumed", false);
                            }
                        });
                    }
                });
            show_toast(
                ui,
                weak,
                win,
                &format!("Clipboard history paused for {minutes}m"),
                false,
            );
        }
    }
}

pub(crate) fn handle_outcome(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    outcome: ExecOutcome,
) {
    handle_outcome_at(rt, ui, win_weak, win, outcome, rt.host.previous_hwnd());
}

fn handle_outcome_at(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    outcome: ExecOutcome,
    target: isize,
) {
    match outcome {
        ExecOutcome::Hide => hide_and_release_ui(rt, ui, win),
        ExecOutcome::KeepOpen => {}
        ExecOutcome::Toast(msg) => show_toast(ui, win_weak, win, &msg, false),
        ExecOutcome::OpenSettings => open_settings_view(rt, win),
        ExecOutcome::OpenSettingsTab(tab) => open_settings_tab(rt, win, tab),
        ExecOutcome::SwitchMode(new_mode) => {
            enter_mode(rt, ui, win, new_mode, String::new());
        }
        ExecOutcome::SwitchModeWithQuery(new_mode, query) => {
            enter_mode(rt, ui, win, new_mode, query);
        }
        ExecOutcome::SetFolderScope(scope) => {
            rt.engine.update_prefs(|p| p.folder_scope = scope);
            if !matches!(ui.borrow().mode, ViewMode::Files) {
                ui.borrow_mut().mode = ViewMode::Files;
            }
            win.set_query(SharedString::new());
            sync_mode_chrome(rt, ui, win);
            submit_query(rt, ui, win, String::new());
            win.invoke_focus_input();
        }
        ExecOutcome::CopyAndToast { text, toast } => match copy_text_to_clipboard(&text, true) {
            Ok(()) => show_toast(ui, win_weak, win, &toast, false),
            Err(e) => show_toast(ui, win_weak, win, &format!("Copy failed: {e}"), true),
        },
        ExecOutcome::PasteText(text) => {
            paste_at(rt, ui, win_weak, win, target, PastePayload::Text(text))
        }
        ExecOutcome::PasteImage(path) => {
            paste_at(rt, ui, win_weak, win, target, PastePayload::Image(path))
        }
        ExecOutcome::PasteFiles(paths) => {
            paste_at(rt, ui, win_weak, win, target, PastePayload::Files(paths))
        }
        ExecOutcome::PauseClipboard { minutes } => {
            set_clipboard_pause(rt, ui, win_weak, win, minutes)
        }
        ExecOutcome::ConfirmClearClipboard => {
            let confirmed = {
                let mut st = ui.borrow_mut();
                let within_window = st
                    .last_clear_confirm
                    .is_some_and(|t| t.elapsed() <= Duration::from_secs(5));
                if within_window {
                    st.last_clear_confirm = None;
                    true
                } else {
                    st.last_clear_confirm = Some(Instant::now());
                    false
                }
            };
            if !confirmed {
                show_toast(
                    ui,
                    win_weak,
                    win,
                    "Press Ctrl+Shift+Del again within 5s to clear unpinned history",
                    true,
                );
            } else {
                let res = {
                    let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                    storage.clear_unpinned_clipboard()
                };
                match res {
                    Ok(removed) => {
                        crate::providers::smart_paste::clear_translation_cache();
                        let _ = rt
                            .clip_tx
                            .try_send(ClipboardPersistJob::CleanupAndVacuum(removed));
                        submit_query(rt, ui, win, win.get_query().to_string());
                        show_toast(
                            ui,
                            win_weak,
                            win,
                            "Cleared unpinned clipboard history",
                            false,
                        );
                    }
                    Err(err) => {
                        show_toast(ui, win_weak, win, &format!("Clear failed: {err}"), true);
                    }
                }
            }
        }
        ExecOutcome::ShowPreview(PreviewContent::AiStream {
            prompt,
            loading: true,
            ..
        }) => {
            start_ai_canvas_stream(rt, win_weak, win, prompt);
        }
        ExecOutcome::ShowPreview(other) => {
            win.set_is_split_mode(true);
            let mut snap = crate::inspector::InspectorSnapshot {
                title: "Preview".into(),
                eyebrow: "Preview".into(),
                ..Default::default()
            };
            match other {
                PreviewContent::Text(t) | PreviewContent::Markdown(t) => snap.text = t,
                PreviewContent::Code { language, content } => {
                    snap.eyebrow = format!("Code · {language}");
                    snap.text = content;
                    snap.is_code = true;
                }
                PreviewContent::ImagePath(p) => snap.image_path = Some(p),
                PreviewContent::Rich {
                    title,
                    text,
                    is_code,
                    image_path,
                    meta,
                } => {
                    snap.title = title;
                    snap.text = text;
                    snap.is_code = is_code;
                    snap.image_path = image_path;
                    snap.meta = meta;
                }
                _ => {}
            }
            apply_inspector_snapshot(rt, win, &snap);
        }
        ExecOutcome::RefreshResults => submit_query(rt, ui, win, win.get_query().to_string()),
        ExecOutcome::RefreshAndToast(msg) => {
            submit_query(rt, ui, win, win.get_query().to_string());
            show_toast(ui, win_weak, win, &msg, false);
        }
    }
}

enum PastePayload {
    Text(String),
    Image(PathBuf),
    Files(Vec<PathBuf>),
}

// ui_bridge still uses the original text/image calling convention.
pub(crate) fn paste_or_warn(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    payload: Result<String, PathBuf>,
) {
    let payload = match payload {
        Ok(text) => PastePayload::Text(text),
        Err(path) => PastePayload::Image(path),
    };
    paste_at(rt, ui, win_weak, win, rt.host.previous_hwnd(), payload);
}

fn paste_at(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    target: isize,
    payload: PastePayload,
) {
    if !is_current_process_elevated() && is_window_elevated(target) {
        let copy_res = match &payload {
            PastePayload::Text(t) => copy_text_to_clipboard(t, true),
            PastePayload::Image(p) => copy_image_to_clipboard(p, true),
            PastePayload::Files(paths) => copy_files_to_clipboard(paths, true),
        };
        match copy_res {
            Ok(()) => show_toast(
                ui,
                win_weak,
                win,
                "Copied — press Ctrl+V (target window is Admin)",
                true,
            ),
            Err(err) => show_toast(ui, win_weak, win, &format!("Copy failed: {err}"), true),
        }
        return;
    }
    hide_immediately(rt, win);
    let res = match payload {
        PastePayload::Text(t) => paste_text_to_window(&t, target),
        PastePayload::Image(p) => paste_image_to_window(&p, target),
        PastePayload::Files(paths) => paste_files_to_window(&paths, target),
    };
    match res {
        Ok(PasteResult::CopiedAdminFallback(msg)) => {
            show_toast(ui, win_weak, win, &msg, true);
        }
        Err(err) => {
            show_toast(ui, win_weak, win, &format!("Paste failed: {err}"), true);
        }
        Ok(PasteResult::Pasted) => {}
    }
}

pub fn handle_escape(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    if win.get_settings_open() {
        close_settings_view(rt, win);
    } else if win.get_action_panel_open() {
        win.set_action_panel_open(false);
        win.set_action_filter(SharedString::new());
        win.invoke_focus_input();
    } else if cancel_ai_stream(rt) {
        win.set_ai_streaming(false);
        win.set_preview_loading(false);
    } else if win.get_ai_panel_active() {
        handle_ai_clear_answer(rt, win);
    } else if !win.get_query().is_empty() {
        win.set_query(SharedString::new());
        sync_window_geometry_for_window(rt, win);
        submit_query(rt, ui, win, String::new());
    } else if rt.engine.prefs().folder_scope.is_some() {
        handle_pop_folder_scope(rt, ui, win);
    } else if !ui.borrow().mode.is_root() {
        reset_to_root_state(rt, ui, win, true);
    } else {
        hide_and_release_ui(rt, ui, win);
    }
}

pub fn handle_back(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    if rt.engine.prefs().folder_scope.is_some() {
        handle_pop_folder_scope(rt, ui, win);
    } else if !ui.borrow().mode.is_root() {
        reset_to_root_state(rt, ui, win, true);
        win.invoke_focus_input();
    }
}

pub fn handle_pop_folder_scope(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
) {
    rt.engine.update_prefs(|p| p.folder_scope = None);
    sync_mode_chrome(rt, ui, win);
    submit_query(rt, ui, win, win.get_query().to_string());
    win.invoke_focus_input();
}

pub fn handle_tab(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
) {
    let mode = ui.borrow().mode.clone();
    let raw_query = win.get_query().to_string();
    if mode.is_root() && raw_query.trim().is_empty() {
        enter_mode(rt, ui, win, ViewMode::AiChat, String::new());
        return;
    }
    let selected_action = {
        let st = ui.borrow();
        st.results.get(st.selected_index).and_then(|item| {
            if matches!(mode, ViewMode::Files) && item.actions.iter().any(|a| a.id == "browse") {
                Some("browse".to_string())
            } else if mode.is_root() && item.actions.iter().any(|a| a.id == "show_in_files") {
                Some("show_in_files".to_string())
            } else {
                None
            }
        })
    };
    if let Some(act_id) = selected_action {
        execute_selected_action(rt, ui, win_weak, Some(act_id));
    } else if mode.is_root() && !raw_query.trim().is_empty() {
        let q = raw_query.trim().to_string();
        enter_mode(rt, ui, win, ViewMode::AiChat, q.clone());
        start_ai_canvas_stream(rt, win_weak, win, q);
    }
}

pub fn handle_cycle_file_filter(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
) {
    let next_filter = {
        let mut label = FileFilter::All;
        rt.engine.update_prefs(|p| {
            p.file_filter = p.file_filter.next();
            label = p.file_filter;
        });
        label
    };
    win.set_file_filter_label(SharedString::from(next_filter.label()));
    submit_query(rt, ui, win, win.get_query().to_string());
}

pub fn handle_copy_preview(ui: &Rc<RefCell<UiState>>, win_weak: &Weak<AppWindow>, win: &AppWindow) {
    let text = {
        let t = win.get_preview_text().to_string();
        if !t.trim().is_empty() {
            t
        } else {
            let big = win.get_preview_big_value().to_string();
            if !big.trim().is_empty() {
                big
            } else {
                win.get_preview_title().to_string()
            }
        }
    };
    if text.trim().is_empty() {
        return;
    }
    match copy_text_to_clipboard(&text, true) {
        Ok(()) => show_toast(ui, win_weak, win, "Copied to clipboard", false),
        Err(e) => show_toast(ui, win_weak, win, &format!("Copy failed: {e}"), true),
    }
}

pub fn handle_trigger_action_shortcut(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    chord: &str,
) {
    let want = normalize_keybind(chord);
    if want.is_empty() {
        return;
    }
    let matched_id = {
        let st = ui.borrow();
        st.all_actions
            .iter()
            .find(|a| normalize_keybind(&a.shortcut) == want)
            .map(|a| a.id.clone())
    };
    if let Some(act_id) = matched_id {
        execute_selected_action(rt, ui, win_weak, Some(act_id));
    }
}

pub fn handle_dispatch_key_chord(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    chord: &str,
) -> bool {
    let Some(win) = win_weak.upgrade() else {
        return false;
    };
    let want = normalize_keybind(chord);
    if want.is_empty() {
        return false;
    }

    enum ChordAction {
        OpenSettings,
        CloseSettings,
        ToggleActions,
        CycleFileFilter,
        Execute(String),
        Noop,
    }

    let action = {
        let settings = rt.settings.read().unwrap_or_else(|e| e.into_inner());
        let kb = &settings.keybinds;
        let settings_open = win.get_settings_open();
        let simple_collapsed = settings.simple_mode
            && !settings_open
            && !win.get_ai_panel_active()
            && win.get_mode_label().is_empty()
            && win.get_query().is_empty();

        if normalize_keybind(&kb.open_settings) == want {
            Some(if settings_open {
                ChordAction::CloseSettings
            } else {
                ChordAction::OpenSettings
            })
        } else if settings_open {
            None
        } else if normalize_keybind(&kb.toggle_actions) == want {
            Some(if simple_collapsed {
                ChordAction::Noop
            } else {
                ChordAction::ToggleActions
            })
        } else if win.get_action_panel_open() || simple_collapsed {
            None
        } else if matches!(ui.borrow().mode, ViewMode::Files)
            && normalize_keybind(&kb.cycle_file_filter) == want
        {
            Some(ChordAction::CycleFileFilter)
        } else {
            // Preserve native TextInput editing chords unless the user explicitly bound a configurable action to them.
            let is_native_edit = matches!(
                want.as_str(),
                "ctrl+a" | "ctrl+c" | "ctrl+v" | "ctrl+x" | "ctrl+z"
            );
            let st = ui.borrow();
            st.all_actions.iter().find_map(|a| {
                let is_configurable = kb.shortcut_for_action(&a.id).is_some();
                if is_native_edit && !is_configurable {
                    return None;
                }
                if normalize_keybind(&a.shortcut) == want {
                    Some(ChordAction::Execute(a.id.clone()))
                } else {
                    None
                }
            })
        }
    };

    match action {
        Some(ChordAction::OpenSettings) => {
            open_settings_view(rt, &win);
            true
        }
        Some(ChordAction::CloseSettings) => {
            close_settings_view(rt, &win);
            true
        }
        Some(ChordAction::ToggleActions) => {
            let next = !win.get_action_panel_open();
            win.set_action_panel_open(next);
            if next {
                win.set_action_filter(SharedString::new());
                win.set_selected_action_index(0);
                filter_actions(ui, &win, "");
            }
            true
        }
        Some(ChordAction::CycleFileFilter) => {
            handle_cycle_file_filter(rt, ui, &win);
            true
        }
        Some(ChordAction::Execute(act_id)) => {
            execute_selected_action(rt, ui, win_weak, Some(act_id));
            true
        }
        Some(ChordAction::Noop) => true,
        None => false,
    }
}

pub fn handle_platform_event(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    event: PlatformEvent,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    match event {
        PlatformEvent::ToggleLauncher => {
            if rt.host.is_logical_open() {
                hide_and_release_ui(rt, ui, &win);
            } else if !rt.host.should_ignore_tray_open() {
                // Skip immediate reopen when an external WM/hotkey trigger stole focus and
                // caused blur-hide right before delivering Wincast_Toggle.
                wake_launcher(rt, ui, &win);
            }
        }
        PlatformEvent::ShowLauncher => wake_launcher(rt, ui, &win),
        PlatformEvent::TrayOpen if !rt.host.should_ignore_tray_open() => {
            wake_launcher(rt, ui, &win);
        }
        PlatformEvent::TrayOpen => {}
        PlatformEvent::TraySettings => {
            open_settings_view(rt, &win);
            if !rt.host.is_logical_open() {
                wake_launcher(rt, ui, &win);
            }
        }
        PlatformEvent::TrayQuit => {
            hide_immediately(rt, &win);
            let g = rt.msg_loop.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.as_ref() {
                h.send(LoopCommand::Shutdown);
            }
            let _ = slint::quit_event_loop();
        }
        PlatformEvent::ThemeChanged(sys_dark) => {
            let mode = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .theme_mode;
            let dark = mode.resolve_dark(sys_dark);
            win.set_dark_mode(dark);
            set_dark_mode(rt.host.launcher_hwnd(), dark);
        }
        PlatformEvent::HotkeyError(msg) => {
            let mut st = win.get_settings_state();
            st.hotkey_error = SharedString::from(msg.as_str());
            win.set_settings_state(st);
            if rt.host.is_logical_open() {
                ui.borrow_mut().pending_hotkey_error_toast = None;
                show_toast(ui, win_weak, &win, &msg, true);
            } else {
                ui.borrow_mut().pending_hotkey_error_toast = Some(msg);
            }
        }
        PlatformEvent::ClipboardText {
            text, source_app, ..
        } => {
            let (allowed, limit) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (
                    s.clipboard_enabled && !s.is_clipboard_app_excluded(source_app.as_deref()),
                    s.clipboard_max_items,
                )
            };
            if allowed {
                let _ = rt.clip_tx.try_send(ClipboardPersistJob::Text {
                    text,
                    source_app,
                    limit,
                });
            }
        }
        PlatformEvent::ClipboardImage {
            hash,
            png_bytes,
            width,
            height,
            source_app,
        } => {
            let (allowed, limit, max_image_mb) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (
                    s.clipboard_enabled && !s.is_clipboard_app_excluded(source_app.as_deref()),
                    s.clipboard_max_items,
                    s.clipboard_max_image_mb,
                )
            };
            if allowed {
                let _ = rt.clip_tx.try_send(ClipboardPersistJob::Image {
                    hash,
                    png_bytes,
                    width,
                    height,
                    source_app,
                    limit,
                    max_image_mb,
                });
            }
        }
        PlatformEvent::ClipboardFiles {
            hash,
            paths,
            source_app,
        } => {
            let (allowed, limit) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (
                    s.clipboard_enabled && !s.is_clipboard_app_excluded(source_app.as_deref()),
                    s.clipboard_max_items,
                )
            };
            if allowed && !paths.is_empty() {
                let _ = rt.clip_tx.try_send(ClipboardPersistJob::Files {
                    hash,
                    paths,
                    source_app,
                    limit,
                });
            }
        }
        PlatformEvent::HotkeyTriggered { id } => dispatch_custom_hotkey(rt, ui, win_weak, id),
    }
}

pub fn maybe_refresh_clipboard_view(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
) {
    if matches!(ui.borrow().mode, ViewMode::Clipboard)
        && (win.get_is_open() || rt.host.is_logical_open())
    {
        submit_query(rt, ui, win, win.get_query().to_string());
    }
}

fn dispatch_custom_hotkey(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    hotkey_id: i32,
) {
    let binding = rt
        .storage
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .list_hotkeys()
        .ok()
        .and_then(|v| v.into_iter().find(|b| b.id == hotkey_id.to_string()));
    let Some(b) = binding else { return };
    match b.target_type.as_str() {
        "app" => {
            let _ = rt
                .apps
                .toggle_or_launch(&b.target_id, rt.host.current_target_monitor());
        }
        "window" => {
            let _ = execute_snap_by_id(&b.target_id, rt.host.snapshot_previous_window());
        }
        "command" => {
            let mode = match b.target_id.as_str() {
                "mode:clipboard" => Some(ViewMode::Clipboard),
                "mode:files" => Some(ViewMode::Files),
                "mode:window_mgr" => Some(ViewMode::WindowManager),
                "mode:kill_process" => Some(ViewMode::KillProcess),
                "mode:smart_paste" => Some(ViewMode::SmartPaste),
                "mode:snippets" => Some(ViewMode::Snippets),
                "mode:quicklinks" => Some(ViewMode::Quicklinks),
                "mode:ai_chat" => Some(ViewMode::AiChat),
                _ => None,
            };
            if let Some(m) = mode {
                if let Some(win) = win_weak.upgrade() {
                    enter_mode(rt, ui, &win, m, String::new());
                    if !rt.host.is_logical_open() {
                        wake_launcher(rt, ui, &win);
                    }
                }
            } else if is_slow_command("system_commands", &b.target_id) {
                let rt_bg = Arc::clone(rt);
                let target_id = b.target_id.clone();
                let prev_hwnd = rt.host.snapshot_previous_window();
                let target = PasteTarget::new(ui, prev_hwnd);
                let monitor = rt.host.current_target_monitor();
                let _ = std::thread::Builder::new()
                    .name("wincast-hotkey-cmd".to_string())
                    .spawn(move || {
                        let env = ExecEnv::new(
                            prev_hwnd,
                            Arc::clone(&rt_bg.storage),
                            Storage::data_dir(),
                        )
                        .with_target_monitor(monitor);
                        let res = rt_bg
                            .engine
                            .execute("system_commands", &target_id, "run", &env);
                        if let Ok(outcome) = res {
                            let _ = slint::invoke_from_event_loop(move || {
                                crate::with_ui_ctx(|rt, ui, weak| {
                                    if let Some(win) = weak.upgrade() {
                                        complete_slow_action(rt, ui, weak, &win, target, outcome);
                                    }
                                });
                            });
                        }
                    });
            } else {
                let env = ExecEnv::new(
                    rt.host.snapshot_previous_window(),
                    Arc::clone(&rt.storage),
                    Storage::data_dir(),
                )
                .with_target_monitor(rt.host.current_target_monitor());
                if let Ok(outcome) = rt
                    .engine
                    .execute("system_commands", &b.target_id, "run", &env)
                    && let Some(win) = win_weak.upgrade()
                {
                    handle_outcome(rt, ui, win_weak, &win, outcome);
                }
            }
        }
        "snippet" => {
            let body = rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .list_snippets()
                .ok()
                .and_then(|v| v.into_iter().find(|sn| sn.id == b.target_id))
                .map(|sn| sn.body);
            if let Some(body) = body {
                let clip = body
                    .contains("{clipboard}")
                    .then(read_clipboard_text)
                    .flatten();
                let _ = paste_text_to_window(
                    &expand_snippet(&body, clip.as_deref()),
                    rt.host.snapshot_previous_window(),
                );
            }
        }
        "quicklink" => {
            let env = ExecEnv::new(
                rt.host.snapshot_previous_window(),
                Arc::clone(&rt.storage),
                Storage::data_dir(),
            )
            .with_target_monitor(rt.host.current_target_monitor());
            let _ = rt.engine.execute(
                "quicklinks",
                &quicklink_hotkey_id(&b.target_id),
                "open",
                &env,
            );
        }
        _ => {}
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
    let w_weak = win_weak.clone();
    ui.borrow()
        .toast_timer
        .start(TimerMode::SingleShot, Duration::from_secs(3), move || {
            if let Some(w) = w_weak.upgrade() {
                w.set_toast_message(SharedString::new());
                w.set_toast_is_warning(false);
            }
        });
}

pub(crate) fn effective_scale_factor(rt: &SharedRuntime, win: &AppWindow) -> f32 {
    rt.host
        .scale_factor_override()
        .unwrap_or_else(|| win.window().scale_factor().max(1.0))
}

pub(crate) fn physical_icon_px(logical_px: f32, dpr: f32) -> u32 {
    (logical_px * dpr.max(1.0)).round().max(16.0) as u32
}

enum PendingIconJob {
    Shell {
        row_idx: usize,
        key: String,
        expected_id: String,
    },
    PngThumb {
        row_idx: usize,
        path: PathBuf,
        expected_id: String,
    },
}

fn resolve_icon(
    rt: &Arc<SharedRuntime>,
    src: &IconSource,
    idx: usize,
    item_id: &str,
    row_icon_px: u32,
    row_thumb_px: u32,
    pending: &mut Vec<PendingIconJob>,
) -> (Image, bool, SharedString) {
    match src {
        IconSource::None => (Image::default(), false, SharedString::new()),
        IconSource::Symbol(sym) => (Image::default(), false, SharedString::from(sym.as_str())),
        IconSource::ShellPath(p) => rt.icons.get_cached_arc(p).map_or_else(
            || {
                pending.push(PendingIconJob::Shell {
                    row_idx: idx,
                    key: p.clone(),
                    expected_id: item_id.to_string(),
                });
                let fallback = if item_id.starts_with("file:") {
                    "files"
                } else {
                    "open_window"
                };
                (Image::default(), false, SharedString::from(fallback))
            },
            |hit| {
                (
                    rgba_to_image_sized(&hit, row_icon_px),
                    true,
                    SharedString::new(),
                )
            },
        ),
        IconSource::PngPath(p) => rt.icons.get_cached_png_thumb(p).map_or_else(
            || {
                pending.push(PendingIconJob::PngThumb {
                    row_idx: idx,
                    path: p.clone(),
                    expected_id: item_id.to_string(),
                });
                (Image::default(), false, SharedString::from("image"))
            },
            |hit| {
                (
                    rgba_to_image_sized(&hit, row_thumb_px),
                    true,
                    SharedString::new(),
                )
            },
        ),
    }
}

pub(crate) fn rgba_to_image(icon: &RgbaIcon) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &icon.rgba,
        icon.width,
        icon.height,
    ))
}

pub(crate) fn rgba_to_image_sized(icon: &RgbaIcon, max_dim: u32) -> Image {
    if icon.width <= max_dim && icon.height <= max_dim {
        return rgba_to_image(icon);
    }
    let scaled = resample_rgba_lanczos3(icon, max_dim, true);
    rgba_to_image(&scaled)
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

#[cfg(test)]
mod tests;
