use super::projection::{parse_excludes_input, parse_roots_input};
use super::{
    ai_config_from_settings, build_ui_settings_state, flash_settings_status, persist_settings,
    provider_str_from_index,
};
use crate::AppWindow;
use crate::app_state::{SharedRuntime, UiState, show_toast};
use crate::extensions::ai_chat::{AiBackend, clear_api_key, save_api_key};
use crate::indexer::service::launch_elevated_service_action;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub(super) fn wire(app: &AppWindow, rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>) {
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_rebuild_file_index(move || {
            let Some(win) = w.upgrade() else { return };
            let idx = Arc::clone(&rt.file_index);
            std::thread::spawn(move || idx.trigger_rebuild());
            flash_settings_status(&ui, &w, &win, "Rebuilding file index...");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_toggle_ntfs_service(move || {
            let Some(win) = w.upgrade() else { return };
            let install = !rt.file_index.is_ntfs_service_active();
            let rt_bg = Arc::clone(&rt);
            let w_bg = w.clone();
            flash_settings_status(
                &ui,
                &w,
                &win,
                if install {
                    "Requesting UAC to install NTFS service..."
                } else {
                    "Requesting UAC to uninstall NTFS service..."
                },
            );
            std::thread::spawn(move || {
                let res = launch_elevated_service_action(install);
                if res.is_ok() {
                    std::thread::sleep(Duration::from_millis(1200));
                    let _ = rt_bg.file_index.probe_service_now();
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win_up) = w_bg.upgrade() {
                        let refreshed = build_ui_settings_state(
                            &rt_bg,
                            win_up.get_settings_state().hotkey_error.as_str(),
                        );
                        win_up.set_settings_state(refreshed);
                        if let Err(err) = res {
                            win_up.set_settings_status(SharedString::from(format!(
                                "NTFS error: {err}"
                            )));
                        }
                    }
                });
            });
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_save_index_paths(move |roots_str, excludes_str| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            next.indexed_roots = parse_roots_input(roots_str.as_str());
            next.excluded_dirs = parse_excludes_input(excludes_str.as_str());
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }
            let roots_pb: Vec<PathBuf> = next.indexed_roots.iter().map(PathBuf::from).collect();
            let excludes = next.excluded_dirs.clone();
            let idx = Arc::clone(&rt.file_index);
            std::thread::spawn(move || idx.reconfigure(roots_pb, excludes));
            let refreshed =
                build_ui_settings_state(&rt, win.get_settings_state().hotkey_error.as_str());
            win.set_settings_state(refreshed);
            flash_settings_status(&ui, &w, &win, "Index paths saved");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_refresh_apps(move || {
            let Some(win) = w.upgrade() else { return };
            flash_settings_status(&ui, &w, &win, "Refreshing apps...");
            let apps = Arc::clone(&rt.apps);
            let w_bg = w.clone();
            std::thread::spawn(move || {
                let count = apps.refresh_now();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win_up) = w_bg.upgrade() {
                        win_up.set_settings_status(SharedString::from(format!(
                            "Indexed {count} apps"
                        )));
                    }
                });
            });
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_save_ai_config(move |provider, model, base_url, system_prompt| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            next.ai_backend = provider_str_from_index(provider).into();
            next.ai_model = model.trim().to_string();
            next.ai_base_url = base_url.trim().to_string();
            next.ai_system_prompt = system_prompt.trim().to_string();
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("AI save failed: {err}"), true);
                return;
            }
            {
                let mut guard = rt.ai_config.write().unwrap_or_else(|e| e.into_inner());
                *guard = ai_config_from_settings(&next);
            }
            let refreshed =
                build_ui_settings_state(&rt, win.get_settings_state().hotkey_error.as_str());
            win.set_settings_state(refreshed);
            flash_settings_status(&ui, &w, &win, "AI settings saved");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_save_ai_api_key(move |key| {
            let Some(win) = w.upgrade() else { return };
            let trimmed = key.trim();
            if trimmed.is_empty() {
                flash_settings_status(&ui, &w, &win, "Enter an API key first");
                return;
            }
            let provider = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .ai_backend
                .clone();
            let backend = AiBackend::from_str_lossy(&provider);
            match save_api_key(backend, trimmed) {
                Ok(()) => {
                    let refreshed = build_ui_settings_state(
                        &rt,
                        win.get_settings_state().hotkey_error.as_str(),
                    );
                    win.set_settings_state(refreshed);
                    flash_settings_status(&ui, &w, &win, "API key saved");
                }
                Err(err) => show_toast(&ui, &w, &win, &format!("Key error: {err}"), true),
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_clear_ai_api_key(move || {
            let Some(win) = w.upgrade() else { return };
            let provider = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .ai_backend
                .clone();
            let backend = AiBackend::from_str_lossy(&provider);
            match clear_api_key(backend) {
                Ok(()) => {
                    let refreshed = build_ui_settings_state(
                        &rt,
                        win.get_settings_state().hotkey_error.as_str(),
                    );
                    win.set_settings_state(refreshed);
                    flash_settings_status(&ui, &w, &win, "API key removed");
                }
                Err(err) => show_toast(&ui, &w, &win, &format!("Key error: {err}"), true),
            }
        });
    }
}
