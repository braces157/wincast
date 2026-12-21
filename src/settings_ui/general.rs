use super::projection::{general_settings, parse_excludes_input};
use super::{
    apply_settings_to_runtime, build_ui_settings_state, flash_settings_status, persist_settings,
};
use crate::AppWindow;
use crate::app_state::{SharedRuntime, UiState, show_toast};
use crate::core::cleanup_files;
use crate::core::storage::Storage;
use crate::platform::launch::open_on_monitor;
use crate::platform::startup::{is_launch_at_startup_enabled, set_launch_at_startup};
use crate::platform::window_host::system_uses_dark_mode;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

fn open_folder_in_explorer(path: &std::path::Path, target_monitor: isize) -> anyhow::Result<()> {
    let _ = std::fs::create_dir_all(path);
    open_on_monitor(&path.to_string_lossy(), target_monitor)
        .map_err(|_| anyhow::anyhow!("Could not open {}", path.display()))
}

pub(super) fn wire(app: &AppWindow, rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>) {
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_changed(move |incoming| {
            let Some(win) = w.upgrade() else { return };
            let prev = rt.settings_snapshot();
            let (mut next, provider_changed) = general_settings(&prev, &incoming);

            let current_startup = is_launch_at_startup_enabled();
            if incoming.launch_at_startup != current_startup {
                if let Err(err) = set_launch_at_startup(incoming.launch_at_startup) {
                    show_toast(&ui, &w, &win, &format!("Startup error: {err}"), true);
                    next.launch_at_startup = current_startup;
                } else {
                    next.launch_at_startup = incoming.launch_at_startup;
                }
            } else {
                next.launch_at_startup = current_startup;
            }

            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }

            let saved_settings = rt.settings_snapshot();
            apply_settings_to_runtime(&rt, &win, &saved_settings, system_uses_dark_mode());
            if saved_settings.simple_mode != prev.simple_mode {
                crate::app_state::submit_query(&rt, &ui, &win, win.get_query().to_string());
                crate::app_state::sync_selection_ui(&rt, &ui, &win);
            } else if saved_settings.show_root_preview != prev.show_root_preview {
                crate::app_state::sync_selection_ui(&rt, &ui, &win);
            }
            let refreshed = build_ui_settings_state(&rt, "");
            win.set_settings_state(refreshed);
            if provider_changed {
                win.invoke_sync_settings_drafts();
            }
            flash_settings_status(&ui, &w, &win, "Saved");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_toggle_clipboard_bump(move |enabled| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            next.clipboard_bump_on_paste = enabled;
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }
            win.set_settings_clipboard_bump_on_paste(enabled);
            flash_settings_status(&ui, &w, &win, "Saved");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_save_clipboard_excluded_apps(move |raw| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            next.clipboard_excluded_apps = parse_excludes_input(raw.as_str());
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }
            win.set_settings_clipboard_excluded_apps(SharedString::from(
                next.clipboard_excluded_apps.join(", "),
            ));
            flash_settings_status(&ui, &w, &win, "Excluded apps saved");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_set_clipboard_retention_days(move |days| {
            let Some(win) = w.upgrade() else { return };
            let clamped = days.max(0) as u32;
            let mut next = rt.settings_snapshot();
            next.clipboard_retention_days = clamped;
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }
            let pruned = {
                let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                let removed = storage.prune_expired_clipboard(clamped).unwrap_or_default();
                let _ = storage.reclaim_space();
                removed
            };
            cleanup_files(&pruned);
            win.set_settings_clipboard_retention_days(clamped as i32);
            crate::app_state::maybe_refresh_clipboard_view(&rt, &ui, &win);
            flash_settings_status(&ui, &w, &win, "Saved");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_set_clipboard_max_image_mb(move |mb| {
            let Some(win) = w.upgrade() else { return };
            let clamped = mb.max(0) as u32;
            let mut next = rt.settings_snapshot();
            next.clipboard_max_image_mb = clamped;
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }
            let max_bytes = u64::from(clamped) * 1024 * 1024;
            let pruned = {
                let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                let removed = storage
                    .prune_clipboard_images_to_budget(max_bytes)
                    .unwrap_or_default();
                let _ = storage.reclaim_space();
                removed
            };
            cleanup_files(&pruned);
            win.set_settings_clipboard_max_image_mb(clamped as i32);
            crate::app_state::maybe_refresh_clipboard_view(&rt, &ui, &win);
            flash_settings_status(&ui, &w, &win, "Saved");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_open_data_folder(move || {
            let Some(win) = w.upgrade() else { return };
            if let Err(err) =
                open_folder_in_explorer(&Storage::data_dir(), rt.host.active_monitor())
            {
                show_toast(&ui, &w, &win, &format!("{err}"), true);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_clear_clipboard(move || {
            let Some(win) = w.upgrade() else { return };
            match rt.clip_tx.clear(&rt.storage, false) {
                Ok(()) => {
                    crate::app_state::maybe_refresh_clipboard_view(&rt, &ui, &win);
                    flash_settings_status(&ui, &w, &win, "Clipboard history cleared");
                }
                Err(err) => show_toast(&ui, &w, &win, &format!("Clear failed: {err}"), true),
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_reset_frecency(move || {
            let Some(win) = w.upgrade() else { return };
            match rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_frecency()
            {
                Ok(()) => flash_settings_status(&ui, &w, &win, "Search ranking reset"),
                Err(err) => show_toast(&ui, &w, &win, &format!("Reset failed: {err}"), true),
            }
        });
    }
}
