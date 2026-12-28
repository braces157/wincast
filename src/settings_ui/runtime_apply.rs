use super::ai_config_from_settings;
use crate::AppWindow;
use crate::app_state::SharedRuntime;
use crate::core::cleanup_files;
use crate::core::settings::{AppSettings, SurfaceOpacity};
use crate::platform::message_loop::{LoopCommand, MessageLoopHandle};
use crate::platform::window_host::{set_backdrop_mode, set_dark_mode};
use slint::SharedString;
use std::collections::HashSet;
use std::sync::Arc;

pub fn apply_settings_to_runtime(
    rt: &Arc<SharedRuntime>,
    win: &AppWindow,
    settings: &AppSettings,
    system_dark: bool,
) {
    win.set_simple_mode(settings.simple_mode);
    crate::app_state::sync_window_geometry_with_settings(rt, win, settings);
    rt.host
        .set_monitor_target(settings.monitor_preference.to_monitor_target());

    let dark = settings.theme_mode.resolve_dark(system_dark);
    win.set_dark_mode(dark);
    set_dark_mode(rt.host.launcher_hwnd(), dark);

    let opacity_idx = match settings.surface_opacity {
        SurfaceOpacity::Frosted => 0,
        SurfaceOpacity::Balanced => 1,
        SurfaceOpacity::Solid => 2,
    };
    win.set_surface_opacity_mode(opacity_idx);
    set_backdrop_mode(
        rt.host.launcher_hwnd(),
        settings.surface_opacity.to_backdrop_mode(),
    );
    win.set_accent_preset(i32::from(settings.accent_preset.min(5)));
    win.set_compact_density(settings.compact_density);
    win.set_show_root_preview(settings.show_root_preview);
    win.set_show_favorites_dock(settings.show_favorites_dock);
    win.set_show_quick_ai_hint(settings.show_quick_ai_hint);
    win.set_settings_clipboard_bump_on_paste(settings.clipboard_bump_on_paste);
    win.set_settings_clipboard_excluded_apps(SharedString::from(
        settings.clipboard_excluded_apps.join(", "),
    ));
    win.set_settings_clipboard_retention_days(settings.clipboard_retention_days as i32);
    win.set_settings_clipboard_max_image_mb(settings.clipboard_max_image_mb as i32);

    let disabled_set: HashSet<String> = settings.disabled_providers.iter().cloned().collect();
    rt.engine.update_prefs(|p| {
        p.root_include_files = settings.root_include_files;
        p.root_max_files = settings.root_max_files;
        p.enable_live_currency_rates = settings.enable_live_currency_rates;
        p.clipboard_enabled = settings.clipboard_enabled;
        p.disabled_providers = disabled_set;
        p.favorites = settings.favorites.clone();
        p.hide_favorites_in_root = settings.show_favorites_dock && !settings.simple_mode;
        p.aliases = settings.aliases.clone();
        p.plugins = crate::plugins::enabled_set(settings);
    });

    {
        let mut ai_guard = rt.ai_config.write().unwrap_or_else(|e| e.into_inner());
        *ai_guard = ai_config_from_settings(settings);
    }

    {
        let mut storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(pruned) = storage.set_clipboard_limit(settings.clipboard_max_items) {
            cleanup_files(&pruned);
        }
    }

    rt.configure_clipboard_capture(settings.clipboard_enabled);
    let msg_guard = rt.msg_loop.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = msg_guard.as_ref() {
        h.send(LoopCommand::UpdateToggleHotkey {
            modifiers: settings.hotkey_modifiers,
            vk: settings.hotkey_vk,
            label: settings.hotkey_label.clone(),
        });
    }
}

pub fn register_saved_global_hotkeys(rt: &Arc<SharedRuntime>, handle: &MessageLoopHandle) {
    let hotkeys = rt
        .storage
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .list_hotkeys()
        .unwrap_or_default();
    for b in hotkeys {
        if let Ok(num_id) = b.id.parse::<i32>() {
            handle.send(LoopCommand::RegisterHotkey {
                id: num_id,
                modifiers: b.modifiers,
                vk: b.vk,
            });
        }
    }
}

pub(crate) fn persist_settings(
    rt: &Arc<SharedRuntime>,
    settings: &AppSettings,
) -> anyhow::Result<()> {
    let normalized = {
        let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        settings.save_normalized(&storage)?
    };
    let mut guard = rt.settings.write().unwrap_or_else(|e| e.into_inner());
    *guard = normalized;
    Ok(())
}
