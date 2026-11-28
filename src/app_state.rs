use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode, VecModel, Weak,
};

use crate::core::engine::{QueryResponse, QueryWorker, SearchEngine};
use crate::core::settings::{AppSettings, Keybinds, normalize_keybind};
use crate::core::storage::{Storage, expand_snippet};
use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, FileFilter, IconSource, PreviewContent, ResultItem, ViewMode,
};
use crate::core::{cleanup_files, format_image_meta, load_png_rgba_scaled, section_for_provider};
use crate::extensions::ai_chat::{AiConfig, AiStreamEvent, AiStreamHandle, start_stream};
use crate::extensions::host::ExtensionHost;
use crate::indexer::FileIndexManager;
use crate::platform::icons::{IconLoader, RgbaIcon};
use crate::platform::message_loop::{LoopCommand, MessageLoopHandle, PlatformEvent};
use crate::platform::paste::{
    PasteResult, copy_image_to_clipboard, copy_text_to_clipboard, is_current_process_elevated,
    is_window_elevated, paste_image_to_window, paste_text_to_window, read_clipboard_text,
};
use crate::platform::window_host::{WindowHost, set_dark_mode};
use crate::providers::apps::AppsProvider;
use crate::providers::files_search::shorten_home_path;
use crate::providers::window_commands::execute_snap_by_id;
use crate::providers::windows_open::OpenWindowsProvider;
use crate::settings_ui::{
    close_settings_view, open_settings_tab, open_settings_view, start_assign_hotkey_for_item,
    start_set_alias_for_item,
};
use crate::{AppWindow, UiActionItem, UiMetaRow, UiResultItem};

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
    pub msg_loop: Mutex<Option<MessageLoopHandle>>,
    pub worker: Mutex<Option<QueryWorker>>,
}

pub struct UiState {
    pub mode: ViewMode,
    pub results: Vec<ResultItem>,
    pub result_model: Rc<VecModel<UiResultItem>>,
    pub selected_index: usize,
    pub current_gen: u64,
    pub all_actions: Vec<ActionItem>,
    pub toast_timer: Timer,
    pub settings_status_timer: Timer,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            mode: ViewMode::Root,
            results: Vec::new(),
            result_model: Rc::new(VecModel::default()),
            selected_index: 0,
            current_gen: 0,
            all_actions: Vec::new(),
            toast_timer: Timer::default(),
            settings_status_timer: Timer::default(),
        }
    }
}

impl UiState {
    pub fn new() -> Self {
        Self::default()
    }
}

pub fn hide_immediately(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    cancel_ai_stream(rt);
    rt.host.set_logical_open(false);
    rt.host.set_pause_blur_hide(false);
    win.set_is_open(false);
    win.set_settings_open(false);
    win.set_action_panel_open(false);
    win.set_preview_image(Image::default());
    win.set_has_preview_image(false);
    win.set_preview_loading(false);
    rt.host.hide_launcher();
    let _ = rt.ext_host.reap_idle();
}

pub fn hide_and_release_ui(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
) {
    cancel_ai_stream(rt);
    rt.host.set_logical_open(false);
    rt.host.set_pause_blur_hide(false);
    win.set_action_panel_open(false);
    win.set_settings_open(false);
    win.set_is_open(false);

    let reset_on_hide = rt.settings.read().unwrap_or_else(|e| e.into_inner()).reset_on_hide;
    if reset_on_hide {
        reset_to_root_state(rt, ui, win, false);
    }

    let (rt_c, weak) = (Arc::clone(rt), win.as_weak());
    Timer::single_shot(Duration::from_millis(115), move || {
        if let Some(w) = weak.upgrade()
            && !rt_c.host.is_logical_open()
            && !rt_c.host.recently_shown()
        {
            hide_immediately(&rt_c, &w);
        }
    });
}

pub fn wake_launcher(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    let _ = rt.ext_host.reap_idle();
    win.set_is_open(false);
    rt.host.show_launcher();
    let weak = win.as_weak();
    Timer::single_shot(Duration::from_millis(1), move || {
        if let Some(w) = weak.upgrade() {
            w.set_is_open(true);
            if !w.get_settings_open() {
                w.invoke_focus_and_select_all();
            }
        }
    });
    if !win.get_settings_open() {
        sync_mode_chrome(rt, ui, win);
        submit_query(rt, ui, win, win.get_query().to_string());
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
    if leaving_files {
        rt.engine.update_prefs(|p| {
            p.folder_scope = None;
            p.file_filter = FileFilter::All;
        });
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
    rt.engine.update_prefs(|p| {
        p.folder_scope = None;
        p.file_filter = FileFilter::All;
    });
    ui.borrow_mut().mode = ViewMode::Root;
    win.set_query(SharedString::new());
    sync_mode_chrome(rt, ui, win);
    if requery {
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
    if !mode.is_split_mode() {
        clear_preview_ui(win);
    }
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
        ui.borrow_mut().current_gen = worker.submit(raw, mode);
        win.set_is_loading(true);
    }
}

pub fn apply_query_response(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    resp: QueryResponse,
) {
    let Some(win) = win_weak.upgrade() else { return };
    let expected_gen = resp.generation;
    let pending: Vec<(usize, String, String)>;
    {
        let mut st = ui.borrow_mut();
        if resp.generation < st.current_gen {
            return;
        }
        st.results = resp.results;
        st.selected_index = 0;

        let settings_snap = rt.settings.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut rows = Vec::with_capacity(st.results.len());
        let mut icon_jobs = Vec::new();
        let mut last_sec = "";
        let mut section_count_before: i32 = 0;
        for (idx, item) in st.results.iter().enumerate() {
            let (icon, has_icon, icon_text) =
                resolve_icon(rt, &item.icon, idx, &item.id, &mut icon_jobs);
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
            let section = if sec != last_sec { last_sec = sec; sec } else { "" };
            let is_favorite = settings_snap.is_favorite(&item.id);
            let alias = settings_snap.aliases.get(&item.id).map(String::as_str).unwrap_or("");
            rows.push(UiResultItem {
                id: item.id.as_str().into(),
                title: item.title.as_str().into(),
                subtitle: item.subtitle.as_str().into(),
                badge: item.badge.as_str().into(),
                section: section.into(),
                section_count_before,
                icon,
                has_icon,
                icon_text: icon_text.into(),
                provider_id: item.provider_id.into(),
                is_calculator: item.provider_id == "calculator",
                is_favorite,
                alias: alias.into(),
            });
            if !section.is_empty() {
                section_count_before += 1;
            }
        }
        st.result_model.set_vec(rows);
        win.set_results(ModelRc::from(st.result_model.clone()));
        win.set_selected_index(0);
        win.set_is_loading(false);
        win.set_mode_label(SharedString::from(resp.mode.label()));
        win.set_placeholder_text(SharedString::from(resp.mode.placeholder()));
        win.set_is_split_mode(resp.mode.is_split_mode());
        win.set_show_file_filter(matches!(resp.mode, ViewMode::Files));
        pending = icon_jobs;
    }

    for (row_idx, key, expected_id) in pending {
        let w_weak = win_weak.clone();
        rt.icons.request(
            key,
            Box::new(move |maybe_rgba| {
                let Some(rgba) = maybe_rgba else { return };
                let _ = slint::invoke_from_event_loop(move || {
                    crate::with_ui_ctx(|_, ui_ctx, _| {
                        if ui_ctx.borrow().current_gen != expected_gen {
                            return;
                        }
                        let Some(w) = w_weak.upgrade() else { return };
                        let model = w.get_results();
                        if let Some(mut row) = model.row_data(row_idx)
                            && row.id.as_str() == expected_id
                        {
                            row.icon = rgba_to_image(&rgba);
                            row.has_icon = true;
                            model.set_row_data(row_idx, row);
                        }
                    });
                });
            }),
        );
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
    matches!(item.provider_id, "apps" | "system_commands" | "window_commands" | "quicklinks")
        && !matches!(item.id.as_str(), "ql:manage" | "snip:manage")
}

pub fn sync_selection_ui(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    let settings = rt.settings.read().unwrap_or_else(|e| e.into_inner()).clone();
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
                    base.push(ActionItem::new("assign_hotkey", "Assign Global Hotkey", "Ctrl+H"));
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
        win.set_actions(ModelRc::default());
        win.set_primary_action_label(SharedString::from("Open"));
        clear_preview_ui(win);
        return;
    };

    let primary = resolved_actions.first().map(|a| a.title.as_str()).unwrap_or("Open");
    win.set_primary_action_label(SharedString::from(primary));
    set_actions_model(win, &resolved_actions, "");

    if !mode.is_split_mode() {
        clear_preview_ui(win);
        return;
    }

    let preview = if matches!(item.preview, PreviewContent::None) {
        rt.engine.build_preview(item.provider_id, &item.id)
    } else {
        item.preview
    };
    set_preview_ui(win, &item.title, &preview);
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
            q.is_empty()
                || a.title.to_lowercase().contains(&q)
                || a.id.to_lowercase().contains(&q)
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

fn is_slow_command(provider_id: &str, item_id: &str) -> bool {
    provider_id == "scripts"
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

pub fn execute_selected_action(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    action_override: Option<String>,
) {
    let Some(win) = win_weak.upgrade() else { return };
    let (item, action_id) = {
        let st = ui.borrow();
        let Some(item) = st.results.get(st.selected_index).cloned() else { return };
        let act = action_override
            .or_else(|| item.actions.first().map(|a| a.id.clone()))
            .unwrap_or_else(|| "default".to_string());
        (item, act)
    };
    win.set_action_panel_open(false);
    win.set_action_filter(SharedString::new());

    if action_id == "toggle_favorite" {
        let added = {
            let mut next = rt.settings.read().unwrap_or_else(|e| e.into_inner()).clone();
            let added = next.toggle_favorite(&item.id);
            let saved = {
                let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                next.save(&storage)
            };
            if saved.is_ok() {
                *rt.settings.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
                rt.engine.update_prefs(|p| p.favorites = next.favorites.clone());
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
                    let ql = item
                        .id
                        .strip_prefix("quicklink:")
                        .and_then(|r| r.split('\x1f').next())
                        .unwrap_or(item.id.as_str());
                    ("quicklink", ql)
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

    let mut env =
        ExecEnv::new(rt.host.previous_hwnd(), Arc::clone(&rt.storage), Storage::data_dir());
    env.clipboard_text = read_clipboard_text();

    if is_slow_command(item.provider_id, &item.id) {
        win.set_is_loading(true);
        let rt_bg = Arc::clone(rt);
        let provider_id = item.provider_id;
        let item_id = item.id;
        let w_bg = win_weak.clone();
        std::thread::spawn(move || {
            let res = rt_bg.engine.execute(provider_id, &item_id, &action_id, &env);
            let _ = slint::invoke_from_event_loop(move || {
                crate::with_ui_ctx(|rt_ui, ui_ctx, _| {
                    let Some(win_up) = w_bg.upgrade() else { return };
                    win_up.set_is_loading(false);
                    match res {
                        Ok(outcome) => handle_outcome(rt_ui, ui_ctx, &w_bg, &win_up, outcome),
                        Err(err) => show_toast(ui_ctx, &w_bg, &win_up, &format!("Error: {err}"), true),
                    }
                });
            });
        });
        return;
    }

    match rt.engine.execute(item.provider_id, &item.id, &action_id, &env) {
        Ok(outcome) => handle_outcome(rt, ui, win_weak, &win, outcome),
        Err(err) => show_toast(ui, win_weak, &win, &format!("Error: {err}"), true),
    }
}

fn handle_outcome(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    outcome: ExecOutcome,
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
        ExecOutcome::PasteText(text) => paste_or_warn(rt, ui, win_weak, win, Ok(text)),
        ExecOutcome::PasteImage(path) => paste_or_warn(rt, ui, win_weak, win, Err(path)),
        ExecOutcome::ShowPreview(PreviewContent::AiStream { prompt, loading: true, .. }) => {
            start_ai_streaming(rt, win_weak, win, prompt);
        }
        ExecOutcome::ShowPreview(other) => {
            win.set_is_split_mode(true);
            set_preview_ui(win, "Preview", &other);
        }
        ExecOutcome::RefreshResults => submit_query(rt, ui, win, win.get_query().to_string()),
    }
}

fn paste_or_warn(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    payload: Result<String, PathBuf>,
) {
    let target = rt.host.previous_hwnd();
    if !is_current_process_elevated() && is_window_elevated(target) {
        match &payload {
            Ok(t) => { let _ = copy_text_to_clipboard(t, true); }
            Err(p) => { let _ = copy_image_to_clipboard(p, true); }
        }
        show_toast(ui, win_weak, win, "Copied — press Ctrl+V (target window is Admin)", true);
        return;
    }
    hide_immediately(rt, win);
    let res = match payload {
        Ok(t) => paste_text_to_window(&t, target),
        Err(p) => paste_image_to_window(&p, target),
    };
    if let Ok(PasteResult::CopiedAdminFallback(msg)) = res {
        show_toast(ui, win_weak, win, &msg, true);
    }
}

fn start_ai_streaming(
    rt: &Arc<SharedRuntime>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    prompt: String,
) {
    cancel_ai_stream(rt);
    win.set_is_split_mode(true);
    set_preview_ui(
        win,
        &format!("AI: {prompt}"),
        &PreviewContent::AiStream { prompt: prompt.clone(), response: String::new(), loading: true },
    );
    let config = rt.ai_config.read().unwrap_or_else(|e| e.into_inner()).clone();
    let w_weak = win_weak.clone();
    let acc = Arc::new(Mutex::new(String::new()));
    let handle = start_stream(
        config,
        prompt,
        Box::new(move |evt| {
            let mut text = acc.lock().unwrap_or_else(|e| e.into_inner());
            let done = match evt {
                AiStreamEvent::Delta(chunk) => { text.push_str(&chunk); false }
                AiStreamEvent::Done => true,
                AiStreamEvent::Error(e) => { text.push_str(&format!("\n\n[Error: {e}]")); true }
                AiStreamEvent::Cancelled => return,
            };
            let snapshot = text.clone();
            drop(text);
            let w_inner = w_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = w_inner.upgrade() {
                    w.set_preview_text(SharedString::from(snapshot));
                    w.set_preview_loading(!done);
                }
            });
        }),
    );
    let mut slot = rt.ai_stream.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(handle);
}

pub fn handle_escape(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    if win.get_settings_open() {
        close_settings_view(rt, win);
    } else if win.get_action_panel_open() {
        win.set_action_panel_open(false);
        win.set_action_filter(SharedString::new());
        win.invoke_focus_input();
    } else if cancel_ai_stream(rt) {
        win.set_preview_loading(false);
    } else if !win.get_query().is_empty() {
        win.set_query(SharedString::new());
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
    if mode.is_root() && win.get_query().is_empty() {
        enter_mode(rt, ui, win, ViewMode::AiChat, String::new());
        return;
    }
    let selected_action = {
        let st = ui.borrow();
        st.results.get(st.selected_index).and_then(|item| {
            if matches!(mode, ViewMode::Files)
                && item.actions.iter().any(|a| a.id == "browse")
            {
                Some("browse".to_string())
            } else if mode.is_root()
                && item.actions.iter().any(|a| a.id == "show_in_files")
            {
                Some("show_in_files".to_string())
            } else {
                None
            }
        })
    };
    if let Some(act_id) = selected_action {
        execute_selected_action(rt, ui, win_weak, Some(act_id));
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

pub fn handle_copy_preview(
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
) {
    let text = win.get_preview_text().to_string();
    if text.trim().is_empty() {
        return;
    }
    match copy_text_to_clipboard(&text, true) {
        Ok(()) => show_toast(ui, win_weak, win, "Copied preview to clipboard", false),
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
    let Some(win) = win_weak.upgrade() else { return false };
    let want = normalize_keybind(chord);
    if want.is_empty() {
        return false;
    }
    let kb = rt.settings.read().unwrap_or_else(|e| e.into_inner()).keybinds.clone();

    if normalize_keybind(&kb.open_settings) == want {
        if win.get_settings_open() {
            close_settings_view(rt, &win);
        } else {
            open_settings_view(rt, &win);
        }
        return true;
    }

    if win.get_settings_open() {
        return false;
    }

    if normalize_keybind(&kb.toggle_actions) == want {
        let next = !win.get_action_panel_open();
        win.set_action_panel_open(next);
        if next {
            win.set_action_filter(SharedString::new());
            win.set_selected_action_index(0);
            filter_actions(ui, &win, "");
        }
        return true;
    }

    if win.get_action_panel_open() {
        return false;
    }

    if matches!(ui.borrow().mode, ViewMode::Files)
        && normalize_keybind(&kb.cycle_file_filter) == want
    {
        handle_cycle_file_filter(rt, ui, &win);
        return true;
    }

    // Preserve native TextInput editing chords unless the user explicitly bound a configurable action to them.
    let is_native_edit = matches!(want.as_str(), "ctrl+a" | "ctrl+c" | "ctrl+v" | "ctrl+x" | "ctrl+z");
    let matched_id = {
        let st = ui.borrow();
        st.all_actions.iter().find_map(|a| {
            let is_configurable = kb.shortcut_for_action(&a.id).is_some();
            if is_native_edit && !is_configurable {
                return None;
            }
            if normalize_keybind(&a.shortcut) == want {
                Some(a.id.clone())
            } else {
                None
            }
        })
    };
    if let Some(act_id) = matched_id {
        execute_selected_action(rt, ui, win_weak, Some(act_id));
        return true;
    }
    false
}

pub fn handle_platform_event(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    event: PlatformEvent,
) {
    let Some(win) = win_weak.upgrade() else { return };
    match event {
        PlatformEvent::ToggleLauncher => {
            if rt.host.is_logical_open() {
                hide_and_release_ui(rt, ui, &win);
            } else {
                wake_launcher(rt, ui, &win);
            }
        }
        PlatformEvent::ShowLauncher => wake_launcher(rt, ui, &win),
        PlatformEvent::TrayOpen if !rt.host.should_ignore_tray_open() => {
            wake_launcher(rt, ui, &win);
        }
        PlatformEvent::TrayOpen => {}
        PlatformEvent::TraySettings => {
            if !rt.host.is_logical_open() {
                wake_launcher(rt, ui, &win);
            }
            open_settings_view(rt, &win);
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
            let mode = rt.settings.read().unwrap_or_else(|e| e.into_inner()).theme_mode;
            let dark = mode.resolve_dark(sys_dark);
            win.set_dark_mode(dark);
            set_dark_mode(rt.host.launcher_hwnd(), dark);
        }
        PlatformEvent::HotkeyError(msg) => {
            let mut st = win.get_settings_state();
            st.hotkey_error = SharedString::from(msg.as_str());
            win.set_settings_state(st);
            show_toast(ui, win_weak, &win, &msg, true);
        }
        PlatformEvent::ClipboardText { text, .. } => {
            let (enabled, limit) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (s.clipboard_enabled, s.clipboard_max_items)
            };
            if enabled {
                let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok((_, p)) = storage.upsert_clipboard_text_with_limit(&text, limit) {
                    cleanup_files(&p);
                }
            }
        }
        PlatformEvent::ClipboardImage { hash, png_bytes, width, height } => {
            let (enabled, limit) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (s.clipboard_enabled, s.clipboard_max_items)
            };
            if !enabled {
                return;
            }
            let dir = Storage::data_dir().join("clipboard");
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("{hash}.png"));
            if std::fs::write(&path, &png_bytes).is_ok() {
                let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok((_, p)) = storage.upsert_clipboard_image_with_limit(
                    &hash,
                    &path.to_string_lossy(),
                    &format!("Image {width}x{height}"),
                    limit,
                ) {
                    cleanup_files(&p);
                }
            }
        }
        PlatformEvent::HotkeyTriggered { id } => dispatch_custom_hotkey(rt, ui, win_weak, id),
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
        "app" => { let _ = rt.apps.toggle_or_launch(&b.target_id); }
        "window" => { let _ = execute_snap_by_id(&b.target_id, rt.host.snapshot_previous_window()); }
        "command" => {
            let mode = match b.target_id.as_str() {
                "mode:clipboard" => Some(ViewMode::Clipboard),
                "mode:files" => Some(ViewMode::Files),
                "mode:window_mgr" => Some(ViewMode::WindowManager),
                "mode:snippets" => Some(ViewMode::Snippets),
                "mode:quicklinks" => Some(ViewMode::Quicklinks),
                "mode:ai_chat" => Some(ViewMode::AiChat),
                _ => None,
            };
            if let Some(m) = mode {
                if let Some(win) = win_weak.upgrade() {
                    wake_launcher(rt, ui, &win);
                    enter_mode(rt, ui, &win, m, String::new());
                }
            } else {
                let env = ExecEnv::new(
                    rt.host.snapshot_previous_window(),
                    Arc::clone(&rt.storage),
                    Storage::data_dir(),
                );
                if let Ok(outcome) = rt.engine.execute("system_commands", &b.target_id, "run", &env)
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
                let _ = paste_text_to_window(
                    &expand_snippet(&body, read_clipboard_text().as_deref()),
                    rt.host.snapshot_previous_window(),
                );
            }
        }
        "quicklink" => {
            let env = ExecEnv::new(
                rt.host.snapshot_previous_window(),
                Arc::clone(&rt.storage),
                Storage::data_dir(),
            );
            let _ = rt.engine.execute("quicklinks", &b.target_id, "open", &env);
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

fn clear_preview_ui(win: &AppWindow) {
    win.set_show_preview(false);
    win.set_preview_title(SharedString::new());
    win.set_preview_text(SharedString::new());
    win.set_preview_is_code(false);
    win.set_preview_image(Image::default());
    win.set_has_preview_image(false);
    win.set_preview_loading(false);
    win.set_preview_meta(ModelRc::default());
}

fn set_preview_ui(win: &AppWindow, title: &str, preview: &PreviewContent) {
    match preview {
        PreviewContent::None => clear_preview_ui(win),
        PreviewContent::Text(t) | PreviewContent::Markdown(t) => {
            win.set_show_preview(true);
            win.set_preview_title(SharedString::from(title));
            win.set_preview_text(SharedString::from(t.as_str()));
            win.set_preview_is_code(false);
            win.set_preview_image(Image::default());
            win.set_has_preview_image(false);
            win.set_preview_loading(false);
            win.set_preview_meta(ModelRc::default());
        }
        PreviewContent::Code { language, content } => {
            win.set_show_preview(true);
            win.set_preview_title(SharedString::from(format!("{title} ({language})")));
            win.set_preview_text(SharedString::from(content.as_str()));
            win.set_preview_is_code(true);
            win.set_preview_image(Image::default());
            win.set_has_preview_image(false);
            win.set_preview_loading(false);
            win.set_preview_meta(ModelRc::default());
        }
        PreviewContent::ImagePath(p) => {
            let (img, has_img, meta_text) = match png_to_image_scaled(p, 560) {
                Some((img, ow, oh)) => (img, true, format_image_meta(p, ow, oh)),
                None => (Image::default(), false, "Image preview unavailable".into()),
            };
            win.set_show_preview(true);
            win.set_preview_title(SharedString::from(title));
            win.set_preview_text(SharedString::from(meta_text));
            win.set_preview_is_code(false);
            win.set_preview_image(img);
            win.set_has_preview_image(has_img);
            win.set_preview_loading(false);
            win.set_preview_meta(ModelRc::default());
        }
        PreviewContent::AiStream { prompt, response, loading } => {
            win.set_show_preview(true);
            win.set_preview_title(SharedString::from(format!("AI: {prompt}")));
            win.set_preview_text(SharedString::from(response.as_str()));
            win.set_preview_is_code(false);
            win.set_preview_image(Image::default());
            win.set_has_preview_image(false);
            win.set_preview_loading(*loading);
            win.set_preview_meta(ModelRc::default());
        }
        PreviewContent::Rich { title: r_title, text, is_code, image_path, meta } => {
            let (img, has_img) = image_path
                .as_deref()
                .and_then(|p| png_to_image_scaled(p, 560))
                .map_or_else(|| (Image::default(), false), |(img, _, _)| (img, true));
            let meta_rows: Vec<UiMetaRow> = meta
                .iter()
                .map(|m| UiMetaRow {
                    label: SharedString::from(m.label.as_str()),
                    value: SharedString::from(m.value.as_str()),
                })
                .collect();
            win.set_show_preview(true);
            win.set_preview_title(SharedString::from(r_title.as_str()));
            win.set_preview_text(SharedString::from(text.as_str()));
            win.set_preview_is_code(*is_code);
            win.set_preview_image(img);
            win.set_has_preview_image(has_img);
            win.set_preview_loading(false);
            win.set_preview_meta(ModelRc::new(VecModel::from(meta_rows)));
        }
    }
}

fn resolve_icon(
    rt: &Arc<SharedRuntime>,
    src: &IconSource,
    idx: usize,
    item_id: &str,
    pending: &mut Vec<(usize, String, String)>,
) -> (Image, bool, String) {
    match src {
        IconSource::None => (Image::default(), false, String::new()),
        IconSource::Symbol(sym) => (Image::default(), false, sym.clone()),
        IconSource::ShellPath(p) => rt.icons.get_cached(p).map_or_else(
            || {
                pending.push((idx, p.clone(), item_id.to_string()));
                let fallback = if item_id.starts_with("file:") {
                    "files"
                } else if item_id.starts_with("win:") {
                    "open_window"
                } else {
                    "window"
                };
                (Image::default(), false, fallback.to_string())
            },
            |hit| (rgba_to_image(&hit), true, String::new()),
        ),
        IconSource::PngPath(p) => png_to_image_scaled(p, 48).map_or_else(
            || (Image::default(), false, "image".into()),
            |(img, _, _)| (img, true, String::new()),
        ),
    }
}

fn rgba_to_image(icon: &RgbaIcon) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &icon.rgba,
        icon.width,
        icon.height,
    ))
}

fn png_to_image_scaled(path: &Path, max_dim: u32) -> Option<(Image, u32, u32)> {
    let (w, h, rgba, ow, oh) = load_png_rgba_scaled(path, max_dim)?;
    Some((
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h)),
        ow,
        oh,
    ))
}

fn cancel_ai_stream(rt: &Arc<SharedRuntime>) -> bool {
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
