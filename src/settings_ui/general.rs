use super::projection::{general_settings, parse_excludes_input};
use super::{
    apply_settings_to_runtime, build_ui_settings_state, flash_settings_status, persist_settings,
};
use crate::AppWindow;
use crate::app_state::{SharedRuntime, UiState, hide_immediately, show_toast};
use crate::core::cleanup_files;
use crate::core::storage::Storage;
use crate::platform::launch::open_on_monitor;
use crate::platform::message_loop::LoopCommand;
use crate::platform::startup::{
    is_current_process_elevated, is_elevated_startup_task_enabled, is_launch_at_startup_enabled,
    relaunch_as_admin, relaunch_non_elevated, set_launch_at_startup_mode,
};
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
            let current_admin = prev.run_as_admin || is_elevated_startup_task_enabled();
            let currently_elevated = is_current_process_elevated();
            let mut relaunch_and_quit = false;

            next.launch_at_startup = incoming.launch_at_startup;
            next.run_as_admin = incoming.run_as_admin;

            if incoming.run_as_admin != current_admin {
                if incoming.run_as_admin {
                    if currently_elevated {
                        if incoming.launch_at_startup
                            && let Err(err) = set_launch_at_startup_mode(true, true)
                        {
                            show_toast(&ui, &w, &win, &format!("Startup error: {err}"), true);
                            next.launch_at_startup = current_startup;
                        }
                    } else {
                        match relaunch_as_admin(incoming.launch_at_startup) {
                            Ok(()) => relaunch_and_quit = true,
                            Err(err) => {
                                show_toast(&ui, &w, &win, &format!("{err}"), true);
                                next.run_as_admin = false;
                            }
                        }
                    }
                } else {
                    if let Err(err) = set_launch_at_startup_mode(incoming.launch_at_startup, false)
                    {
                        show_toast(&ui, &w, &win, &format!("Startup error: {err}"), true);
                        next.run_as_admin = current_admin;
                        next.launch_at_startup = current_startup;
                    } else if currently_elevated {
                        match relaunch_non_elevated() {
                            Ok(()) => relaunch_and_quit = true,
                            Err(err) => {
                                show_toast(&ui, &w, &win, &format!("Relaunch failed: {err}"), true);
                            }
                        }
                    }
                }
            } else if incoming.launch_at_startup != current_startup
                && let Err(err) =
                    set_launch_at_startup_mode(incoming.launch_at_startup, next.run_as_admin)
            {
                show_toast(&ui, &w, &win, &format!("Startup error: {err}"), true);
                next.launch_at_startup = current_startup;
            }

            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }

            if relaunch_and_quit {
                hide_immediately(&rt, &win);
                let g = rt.msg_loop.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(h) = g.as_ref() {
                    h.send(LoopCommand::Shutdown);
                }
                let _ = slint::quit_event_loop();
                return;
            }

            let saved_settings = rt.settings_snapshot();
            apply_settings_to_runtime(&rt, &win, &saved_settings, system_uses_dark_mode());
            let mode_changed = saved_settings.simple_mode != prev.simple_mode;
            let dock_changed = saved_settings.show_favorites_dock != prev.show_favorites_dock;
            if mode_changed || dock_changed {
                crate::app_state::submit_query(&rt, &ui, &win, win.get_query().to_string());
            }
            if dock_changed && saved_settings.show_favorites_dock {
                crate::ui_bridge::refresh_favorites_dock(&rt, &ui, &win, &w);
            }
            if mode_changed || saved_settings.show_root_preview != prev.show_root_preview {
                crate::app_state::sync_selection_ui(&rt, &ui, &win);
            }
            win.set_settings_state(build_ui_settings_state(&rt, ""));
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
