use super::hotkeys_library::RecordingTarget;
use super::{build_ui_settings_state, refresh_settings_lists};
use crate::AppWindow;
use crate::app_state::{SharedRuntime, UiState};
use slint::{ComponentHandle, SharedString, TimerMode, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub fn open_settings_view(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    let prev_err = win.get_settings_state().hotkey_error.to_string();
    let state = build_ui_settings_state(rt, &prev_err);
    let (bump_on_paste, excluded_apps, retention_days, max_image_mb) = {
        let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
        (
            s.clipboard_bump_on_paste,
            s.clipboard_excluded_apps.join(", "),
            s.clipboard_retention_days as i32,
            s.clipboard_max_image_mb as i32,
        )
    };
    win.set_action_panel_open(false);
    win.set_settings_state(state);
    win.set_settings_clipboard_bump_on_paste(bump_on_paste);
    win.set_settings_clipboard_excluded_apps(SharedString::from(excluded_apps));
    win.set_settings_clipboard_retention_days(retention_days);
    win.set_settings_clipboard_max_image_mb(max_image_mb);
    refresh_settings_lists(rt, win);
    win.set_settings_plugin_filter(SharedString::new());
    super::plugins::refresh_plugin_list(rt, win);
    win.set_settings_open(true);
    crate::app_state::sync_window_geometry_for_window(rt, win);
    win.invoke_sync_settings_drafts();
    rt.host.set_pause_blur_hide(true);
}

pub fn open_settings_tab(rt: &Arc<SharedRuntime>, win: &AppWindow, tab: i32) {
    win.set_settings_tab(tab);
    open_settings_view(rt, win);
}

pub fn start_assign_hotkey_for_item(
    rt: &Arc<SharedRuntime>,
    win: &AppWindow,
    target_type: &str,
    target_id: &str,
    title: &str,
) {
    win.set_pending_hotkey_title(SharedString::from(title));
    win.set_pending_alias_item_id(SharedString::new());
    win.set_pending_alias_title(SharedString::new());
    open_settings_tab(rt, win, 2);
    win.set_recording_keybind(
        RecordingTarget::Global {
            kind: target_type,
            id: target_id,
        }
        .label(),
    );
}

pub fn start_set_alias_for_item(
    rt: &Arc<SharedRuntime>,
    win: &AppWindow,
    item_id: &str,
    title: &str,
) {
    win.set_pending_hotkey_title(SharedString::new());
    win.set_recording_keybind(SharedString::new());
    win.set_pending_alias_item_id(SharedString::from(item_id));
    win.set_pending_alias_title(SharedString::from(title));
    open_settings_tab(rt, win, 2);
}

pub fn close_settings_view(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    win.set_recording_keybind(SharedString::new());
    win.set_pending_hotkey_title(SharedString::new());
    win.set_pending_alias_item_id(SharedString::new());
    win.set_pending_alias_title(SharedString::new());
    win.set_settings_open(false);
    win.set_settings_plugins(slint::ModelRc::default());
    crate::app_state::sync_window_geometry_for_window(rt, win);
    rt.host.set_pause_blur_hide(false);
    // Image completions are ignored while Settings covers the inspector.
    crate::with_ui_ctx(|runtime, ui, _| {
        if Arc::ptr_eq(rt, runtime) {
            crate::app_state::sync_selection_ui(rt, ui, win);
        }
    });
    win.invoke_focus_input();
}

pub fn flash_settings_status(
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    text: &str,
) {
    win.set_settings_status(SharedString::from(text));
    let w_weak = win_weak.clone();
    ui.borrow().settings_status_timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(2200),
        move || {
            if let Some(w) = w_weak.upgrade() {
                w.set_settings_status(SharedString::new());
            }
        },
    );
}

pub(super) fn wire(app: &AppWindow, rt: &Arc<SharedRuntime>) {
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_open_settings(move || {
            if let Some(win) = w.upgrade() {
                open_settings_view(&rt, &win);
            }
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_toggle_settings(move || {
            if let Some(win) = w.upgrade() {
                if win.get_settings_open() {
                    close_settings_view(&rt, &win);
                } else {
                    open_settings_view(&rt, &win);
                }
            }
        });
    }
}
