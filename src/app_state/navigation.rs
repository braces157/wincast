use super::actions::close_actions;
use super::query::clear_results;
use super::{
    SharedRuntime, UiState, cancel_ai_stream, execute_selected_action, hide_and_release_ui,
    is_simple_collapsed, show_toast, submit_query, sync_window_geometry_for_window,
};
use crate::AppWindow;
use crate::core::engine::SearchEngine;
use crate::core::settings::normalize_keybind;
use crate::core::types::{ClipboardFilter, FileFilter, ViewMode};
use crate::platform::paste::copy_text_to_clipboard;
use crate::providers::files_search::shorten_home_path;
use crate::settings_ui::{close_settings_view, open_settings_view};
use crate::ui_bridge::{clear_inspector_ui, handle_ai_clear_answer, start_ai_canvas_stream};
use slint::{SharedString, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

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
        {
            let mut st = ui.borrow_mut();
            st.current_gen = rt.engine.next_generation();
            st.accept_responses = false;
        }
        clear_results(ui, win);
    } else {
        submit_query(rt, ui, win, String::new());
    }
}

pub(super) fn sync_mode_chrome(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
) {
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

pub fn handle_escape(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow) {
    if win.get_settings_open() {
        close_settings_view(rt, win);
    } else if win.get_action_panel_open() {
        close_actions(win);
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
        let kb = rt
            .settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keybinds
            .clone();
        let settings_open = win.get_settings_open();
        let simple_collapsed = is_simple_collapsed(rt, &win);

        if normalize_keybind(&kb.open_settings) == want {
            Some(if settings_open {
                ChordAction::CloseSettings
            } else {
                ChordAction::OpenSettings
            })
        } else if settings_open {
            None
        } else if normalize_keybind(&kb.toggle_actions) == want {
            Some(if simple_collapsed || win.get_ai_panel_active() {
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
            win.invoke_toggle_action_panel();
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
