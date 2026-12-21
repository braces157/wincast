use super::{
    apply_settings_to_runtime, build_ui_settings_state, flash_settings_status, persist_settings,
    refresh_settings_lists,
};
use crate::AppWindow;
use crate::app_state::{SharedRuntime, UiState, quicklink_hotkey_id, show_toast};
use crate::core::settings::parse_global_hotkey;
use crate::core::types::{HotkeyBinding, Quicklink, Snippet};
use crate::platform::message_loop::LoopCommand;
use crate::platform::window_host::system_uses_dark_mode;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RecordingTarget<'a> {
    Launcher,
    Global { kind: &'a str, id: &'a str },
    Action(&'a str),
}

impl<'a> RecordingTarget<'a> {
    pub(super) fn parse(raw: &'a str) -> Option<Self> {
        if raw == "launcher_hotkey" {
            return Some(Self::Launcher);
        }
        if let Some(rest) = raw.strip_prefix("global:") {
            let (kind, id) = rest.split_once(':')?;
            return (!kind.is_empty() && !id.is_empty()).then_some(Self::Global { kind, id });
        }
        Some(Self::Action(raw))
    }

    pub(super) fn label(self) -> SharedString {
        match self {
            Self::Launcher => "launcher_hotkey".into(),
            Self::Global { kind, id } => format!("global:{kind}:{id}").into(),
            Self::Action(id) => id.into(),
        }
    }
}

fn save_global_binding(
    rt: &SharedRuntime,
    target_type: &str,
    target_id: &str,
    mods: u32,
    vk: u32,
    display: &str,
) -> anyhow::Result<i32> {
    let target_id = if target_type == "quicklink" {
        quicklink_hotkey_id(target_id)
    } else {
        target_id.to_owned()
    };

    let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
    let existing = storage.list_hotkeys()?;
    let chosen_id: i32 = existing
        .iter()
        .find(|b| {
            b.target_type == target_type
                && (b.target_id == target_id
                    || (target_type == "quicklink"
                        && quicklink_hotkey_id(&b.target_id) == target_id))
        })
        .and_then(|b| b.id.parse::<i32>().ok())
        .unwrap_or_else(|| {
            existing
                .iter()
                .filter_map(|b| b.id.parse::<i32>().ok())
                .max()
                .unwrap_or(99)
                .max(99)
                + 1
        });
    let binding = HotkeyBinding {
        id: chosen_id.to_string(),
        target_type: target_type.to_string(),
        target_id,
        modifiers: mods,
        vk,
        display: display.into(),
    };
    storage.upsert_hotkey(&binding)?;
    Ok(chosen_id)
}

pub(super) fn wire(app: &AppWindow, rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>) {
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_record_keybind(move |id, chord| {
            let Some(win) = w.upgrade() else { return };
            let Some(target) = RecordingTarget::parse(id.as_str()) else {
                return;
            };
            if let RecordingTarget::Action(id_str) = target {
                let mut next = rt.settings_snapshot();
                if !next.keybinds.set_by_id(id_str, chord.as_str()) {
                    flash_settings_status(
                        &ui,
                        &w,
                        &win,
                        "Use Tab, F1–F12, Shift+Enter, or Ctrl/Alt + key",
                    );
                    return;
                }
                if let Err(err) = persist_settings(&rt, &next) {
                    show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                    return;
                }
                let refreshed =
                    build_ui_settings_state(&rt, win.get_settings_state().hotkey_error.as_str());
                win.set_settings_state(refreshed);
                crate::app_state::sync_selection_ui(&rt, &ui, &win);
                flash_settings_status(&ui, &w, &win, "Shortcut saved");
                return;
            }
            let Some((mods, vk, display)) = parse_global_hotkey(chord.as_str()) else {
                flash_settings_status(
                    &ui,
                    &w,
                    &win,
                    "Global hotkey requires Ctrl/Alt/Win + key or F1–F12",
                );
                return;
            };
            if let RecordingTarget::Global {
                kind: target_type,
                id: target_id,
            } = target
            {
                let numeric_id =
                    match save_global_binding(&rt, target_type, target_id, mods, vk, &display) {
                        Ok(id) => id,
                        Err(err) => {
                            show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                            return;
                        }
                    };
                if let Some(h) = rt
                    .msg_loop
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    h.send(LoopCommand::RegisterHotkey {
                        id: numeric_id,
                        modifiers: mods,
                        vk,
                    });
                }
                win.set_pending_hotkey_title(SharedString::new());
                refresh_settings_lists(&rt, &win);
                flash_settings_status(&ui, &w, &win, &format!("Bound global hotkey {display}"));
                return;
            }

            let mut next = rt.settings_snapshot();
            next.hotkey_label = display;
            next.hotkey_modifiers = mods;
            next.hotkey_vk = vk;
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }
            apply_settings_to_runtime(&rt, &win, &next, system_uses_dark_mode());
            win.set_settings_state(build_ui_settings_state(&rt, ""));
            flash_settings_status(&ui, &w, &win, "Launcher hotkey updated");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_reset_keybind(move |id| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            if !next.keybinds.reset_by_id(id.as_str()) {
                return;
            }
            if let Err(err) = persist_settings(&rt, &next) {
                show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                return;
            }
            let refreshed =
                build_ui_settings_state(&rt, win.get_settings_state().hotkey_error.as_str());
            win.set_settings_state(refreshed);
            crate::app_state::sync_selection_ui(&rt, &ui, &win);
            flash_settings_status(
                &ui,
                &w,
                &win,
                if id.as_str() == "all" {
                    "Shortcuts reset to defaults"
                } else {
                    "Shortcut reset"
                },
            );
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_remove_favorite(move |id| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            next.favorites.retain(|f| f != id.as_str());
            if persist_settings(&rt, &next).is_ok() {
                rt.engine
                    .update_prefs(|p| p.favorites = next.favorites.clone());
                refresh_settings_lists(&rt, &win);
                crate::app_state::submit_query(&rt, &ui, &win, win.get_query().to_string());
                flash_settings_status(&ui, &w, &win, "Removed from Favorites");
            } else {
                show_toast(&ui, &w, &win, "Could not remove favorite", true);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_remove_global_hotkey(move |id| {
            let Some(win) = w.upgrade() else { return };
            let removed = rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .delete_hotkey(id.as_str());
            if let Err(err) = removed {
                show_toast(
                    &ui,
                    &w,
                    &win,
                    &format!("Hotkey removal failed: {err}"),
                    true,
                );
                return;
            }
            if let Ok(num_id) = id.as_str().parse::<i32>()
                && let Some(h) = rt
                    .msg_loop
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
            {
                h.send(LoopCommand::UnregisterHotkey { id: num_id });
            }
            refresh_settings_lists(&rt, &win);
            flash_settings_status(&ui, &w, &win, "Global hotkey removed");
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_save_alias(move |item_id, alias| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            next.set_alias(item_id.as_str(), alias.as_str());
            if persist_settings(&rt, &next).is_ok() {
                rt.engine.update_prefs(|p| p.aliases = next.aliases.clone());
                win.set_pending_alias_item_id(SharedString::new());
                win.set_pending_alias_title(SharedString::new());
                refresh_settings_lists(&rt, &win);
                crate::app_state::submit_query(&rt, &ui, &win, win.get_query().to_string());
                flash_settings_status(&ui, &w, &win, "Alias saved");
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_remove_alias(move |item_id| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt.settings_snapshot();
            next.remove_alias(item_id.as_str());
            if persist_settings(&rt, &next).is_ok() {
                rt.engine.update_prefs(|p| p.aliases = next.aliases.clone());
                refresh_settings_lists(&rt, &win);
                crate::app_state::submit_query(&rt, &ui, &win, win.get_query().to_string());
                flash_settings_status(&ui, &w, &win, "Alias removed");
            }
        });
    }
    {
        let w = app.as_weak();
        app.on_settings_cancel_pending_alias(move || {
            if let Some(win) = w.upgrade() {
                win.set_pending_alias_item_id(SharedString::new());
                win.set_pending_alias_title(SharedString::new());
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_add_quicklink(move |name, keyword, template| {
            let Some(win) = w.upgrade() else { return };
            let name = name.trim().to_string();
            let keyword = keyword.trim().to_lowercase();
            let template = template.trim().to_string();
            if name.is_empty() || template.is_empty() {
                return;
            }
            let id = format!(
                "ql_{}",
                &blake3::hash(format!("{name}:{keyword}:{template}").as_bytes()).to_hex()[..10]
            );
            let ql = Quicklink {
                id,
                keyword,
                name,
                template,
            };
            if rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .upsert_quicklink(&ql)
                .is_ok()
            {
                refresh_settings_lists(&rt, &win);
                flash_settings_status(&ui, &w, &win, "Quicklink added");
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_delete_quicklink(move |id| {
            let Some(win) = w.upgrade() else { return };
            if rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .delete_quicklink(id.as_str())
                .is_ok()
            {
                refresh_settings_lists(&rt, &win);
                flash_settings_status(&ui, &w, &win, "Quicklink deleted");
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_add_snippet(move |name, keyword, body| {
            let Some(win) = w.upgrade() else { return };
            let name = name.trim().to_string();
            let keyword = keyword.trim().to_string();
            let body = body.trim().to_string();
            if name.is_empty() || body.is_empty() {
                return;
            }
            let id = format!(
                "sn_{}",
                &blake3::hash(format!("{name}:{keyword}:{body}").as_bytes()).to_hex()[..10]
            );
            let sn = Snippet {
                id,
                keyword,
                name,
                body,
            };
            if rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .upsert_snippet(&sn)
                .is_ok()
            {
                refresh_settings_lists(&rt, &win);
                flash_settings_status(&ui, &w, &win, "Snippet added");
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_delete_snippet(move |id| {
            let Some(win) = w.upgrade() else { return };
            if rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .delete_snippet(id.as_str())
                .is_ok()
            {
                refresh_settings_lists(&rt, &win);
                flash_settings_status(&ui, &w, &win, "Snippet deleted");
            }
        });
    }
}
