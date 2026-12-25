use super::clipboard_persist::set_clipboard_pause;
use super::navigation::sync_mode_chrome;
use super::{
    SharedRuntime, UiState, enter_mode, hide_and_release_ui, hide_immediately, is_simple_collapsed,
    show_toast, submit_query,
};
use crate::AppWindow;
use crate::core::storage::Storage;
use crate::core::types::{ExecEnv, ExecOutcome, PreviewContent, ViewMode};
use crate::platform::paste::{
    PasteResult, copy_files_to_clipboard, copy_image_to_clipboard, copy_text_to_clipboard,
    is_current_process_elevated, is_window_elevated, paste_files_to_window, paste_image_to_window,
    paste_text_to_window,
};
use crate::providers::quicklinks::{decode_quicklink_item_id, encode_quicklink_item_id};
use crate::settings_ui::{
    open_settings_tab, open_settings_view, start_assign_hotkey_for_item, start_set_alias_for_item,
};
use crate::ui_bridge::{apply_inspector_snapshot, start_ai_canvas_stream};
use slint::{SharedString, Weak};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) fn close_actions(win: &AppWindow) {
    win.set_action_panel_open(false);
    win.set_action_filter(SharedString::new());
}

#[derive(Clone, Copy)]
pub(super) struct PasteTarget {
    hwnd: isize,
    session: u64,
}

impl PasteTarget {
    pub(super) fn new(ui: &RefCell<UiState>, hwnd: isize) -> Self {
        Self {
            hwnd,
            session: ui.borrow().launcher_session,
        }
    }

    pub(super) fn is_current(self, session: u64, open: bool, hwnd: isize) -> bool {
        open && self.session == session && self.hwnd != 0 && self.hwnd == hwnd
    }
}

pub(super) fn complete_slow_action(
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

pub(super) fn is_slow_command(provider_id: &str, item_id: &str) -> bool {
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
    if action_id == "toggle_favorite" {
        let mut next = rt.settings_snapshot();
        let added = next.toggle_favorite(&item.id);
        if let Err(err) = crate::settings_ui::persist_settings(rt, &next) {
            show_toast(ui, win_weak, &win, &format!("Save failed: {err}"), true);
            return;
        }
        rt.engine.update_prefs(|p| p.favorites = next.favorites);
        close_actions(&win);
        let msg = if added {
            format!("Pinned {} to Favorites", item.title)
        } else {
            format!("Removed {} from Favorites", item.title)
        };
        show_toast(ui, win_weak, &win, &msg, false);
        submit_query(rt, ui, &win, win.get_query().to_string());
        return;
    }

    close_actions(&win);
    if action_id == "toggle_plugin" {
        toggle_plugin_of_item(rt, ui, win_weak, &win, &item.id);
        return;
    }
    if action_id == "assign_hotkey" {
        let (target_type, target_id) = match item.provider_id {
            "apps" => ("app", item.id.as_str()),
            "window_commands" => ("window", item.id.as_str()),
            "system_commands" => ("command", item.id.as_str()),
            crate::plugins::PROVIDER_ID => ("plugin", item.id.as_str()),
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

    let results_gen = ui.borrow().results_generation;
    let env = ExecEnv::new(
        rt.host.previous_hwnd(),
        Arc::clone(&rt.storage),
        Storage::data_dir(),
    )
    .with_target_monitor(rt.host.active_monitor())
    .with_query_generation(results_gen);

    if is_slow_command(item.provider_id, &item.id)
        || (item.provider_id == crate::plugins::PROVIDER_ID
            && crate::plugins::is_slow_action(&item.id, &action_id))
    {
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

fn toggle_plugin_of_item(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    item_id: &str,
) {
    let Some(plugin) = crate::plugins::plugin_for_item(item_id) else {
        return;
    };
    match crate::settings_ui::toggle_plugin(rt, plugin) {
        Ok(on) => {
            let state = if on { "on" } else { "off" };
            show_toast(
                ui,
                win_weak,
                win,
                &format!("Turned {state} {}", plugin.name),
                false,
            );
            submit_query(rt, ui, win, win.get_query().to_string());
        }
        Err(err) => show_toast(ui, win_weak, win, &format!("Save failed: {err}"), true),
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
                match rt.clip_tx.clear(&rt.storage, true) {
                    Ok(()) => {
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
                PreviewContent::Pixels { image, text, meta } => {
                    snap.image = Some(image);
                    snap.text = text;
                    snap.meta = meta;
                }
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
