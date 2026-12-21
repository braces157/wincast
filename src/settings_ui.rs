use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, TimerMode, VecModel, Weak};

use crate::app_state::{SharedRuntime, UiState, quicklink_hotkey_id, show_toast};
use crate::core::cleanup_files;
use crate::core::settings::{
    AppSettings, MonitorPreference, SurfaceOpacity, ThemeMode, WindowSizePreset,
    parse_global_hotkey,
};
use crate::core::storage::Storage;
use crate::core::types::{HotkeyBinding, Quicklink, Snippet};
use crate::extensions::ai_chat::{AiBackend, AiConfig, clear_api_key, load_api_key, save_api_key};
use crate::indexer::format_count;
use crate::indexer::service::launch_elevated_service_action;
use crate::platform::launch::open_on_monitor;
use crate::platform::message_loop::{LoopCommand, MessageLoopHandle};
use crate::platform::startup::{is_launch_at_startup_enabled, set_launch_at_startup};
use crate::platform::window_host::{set_backdrop_mode, set_dark_mode, system_uses_dark_mode};
use crate::{
    AppWindow, UiAliasItem, UiFavoriteItem, UiGlobalHotkeyItem, UiQuicklinkItem, UiSettingsState,
    UiSnippetItem,
};

const UI_HOTKEY_PRESETS: &[&str] = &[
    "Alt+Space",
    "Ctrl+Space",
    "Ctrl+Shift+Space",
    "Alt+Q",
    "Ctrl+Alt+Space",
];

pub fn default_model_and_endpoint_for_provider(provider: &str) -> (&'static str, &'static str) {
    match provider.trim().to_ascii_lowercase().as_str() {
        "deepseek" | "dsh" => ("deepseek-chat", "https://api.deepseek.com/v1"),
        "openai" => ("gpt-4o-mini", "https://api.openai.com/v1/chat/completions"),
        "anthropic" => (
            "claude-3-5-sonnet-latest",
            "https://api.anthropic.com/v1/messages",
        ),
        "gemini" => (
            "gemini-2.0-flash",
            "https://generativelanguage.googleapis.com",
        ),
        "custom" => ("gpt-4o-mini", "https://api.openai.com/v1/chat/completions"),
        _ => ("llama3.2", "http://localhost:11434"),
    }
}

pub fn ai_config_from_settings(s: &AppSettings) -> AiConfig {
    let backend = AiBackend::from_str_lossy(&s.ai_backend);
    let (default_model, default_endpoint) = default_model_and_endpoint_for_provider(&s.ai_backend);
    let endpoint = if s.ai_base_url.trim().is_empty() {
        default_endpoint.to_string()
    } else {
        s.ai_base_url.trim().to_string()
    };
    let model = if s.ai_model.trim().is_empty() {
        default_model.to_string()
    } else {
        s.ai_model.trim().to_string()
    };
    let system_prompt = {
        let p = s.ai_system_prompt.trim();
        (!p.is_empty()).then(|| p.to_string())
    };
    AiConfig {
        backend,
        endpoint,
        model,
        system_prompt,
    }
}

pub fn provider_index_from_str(s: &str) -> i32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "openai" => 1,
        "anthropic" => 2,
        "gemini" => 3,
        "deepseek" | "dsh" => 4,
        "custom" => 5,
        _ => 0,
    }
}

pub fn provider_str_from_index(idx: i32) -> &'static str {
    match idx {
        1 => "openai",
        2 => "anthropic",
        3 => "gemini",
        4 => "deepseek",
        5 => "custom",
        _ => "ollama",
    }
}

fn hotkey_index_from_label(label: &str) -> i32 {
    UI_HOTKEY_PRESETS
        .iter()
        .position(|p| p.eq_ignore_ascii_case(label.trim()))
        .map(|i| i as i32)
        .unwrap_or(-1)
}

fn hotkey_label_from_index(idx: i32) -> &'static str {
    UI_HOTKEY_PRESETS
        .get(idx.max(0) as usize)
        .copied()
        .unwrap_or("Alt+Space")
}

fn has_api_key_for_provider(provider_str: &str) -> bool {
    let backend = AiBackend::from_str_lossy(provider_str);
    load_api_key(backend)
        .ok()
        .flatten()
        .is_some_and(|k| !k.trim().is_empty())
}

pub fn build_ui_settings_state(rt: &Arc<SharedRuntime>, hotkey_error: &str) -> UiSettingsState {
    let settings = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let idx_summary = rt.file_index.status_summary();
    let disabled: HashSet<&str> = settings
        .disabled_providers
        .iter()
        .map(String::as_str)
        .collect();

    let index_status_title = if idx_summary.is_ntfs_service {
        if idx_summary.is_indexing {
            "NTFS Service scanning…"
        } else {
            "NTFS Live Service"
        }
    } else if idx_summary.is_indexing {
        "Indexing local drives…"
    } else {
        "Native Local Index"
    };

    UiSettingsState {
        hotkey_preset: hotkey_index_from_label(&settings.hotkey_label),
        hotkey_label: SharedString::from(settings.hotkey_label),
        hotkey_error: SharedString::from(hotkey_error),
        launch_at_startup: is_launch_at_startup_enabled(),
        preferred_monitor: match settings.monitor_preference {
            MonitorPreference::FocusedWindow => 0,
            MonitorPreference::MouseCursor => 1,
            MonitorPreference::Primary => 2,
        },
        reset_query_on_hide: settings.reset_on_hide,
        clipboard_enabled: settings.clipboard_enabled,
        clipboard_max_items: settings.clipboard_max_items as i32,

        theme_mode: match settings.theme_mode {
            ThemeMode::System => 0,
            ThemeMode::Dark => 1,
            ThemeMode::Light => 2,
        },
        window_size_preset: match settings.window_size {
            WindowSizePreset::Compact => 0,
            WindowSizePreset::Default => 1,
            WindowSizePreset::Large => 2,
        },
        surface_opacity_mode: match settings.surface_opacity {
            SurfaceOpacity::Frosted => 0,
            SurfaceOpacity::Balanced => 1,
            SurfaceOpacity::Solid => 2,
        },
        accent_preset: i32::from(settings.accent_preset.min(5)),
        compact_density: settings.compact_density,
        simple_mode: settings.simple_mode,
        show_root_preview: settings.show_root_preview,
        show_favorites_dock: settings.show_favorites_dock,
        show_quick_ai_hint: settings.show_quick_ai_hint,

        root_include_files: settings.root_include_files,
        root_max_files: settings.root_max_files as i32,
        live_currency_enabled: settings.enable_live_currency_rates,
        index_status_text: SharedString::from(index_status_title),
        index_file_count_text: SharedString::from(format!(
            "{} items indexed",
            format_count(idx_summary.file_count)
        )),
        ntfs_service_active: idx_summary.is_ntfs_service,
        indexed_folders: SharedString::from(settings.indexed_roots.join("; ")),
        excluded_folders: SharedString::from(settings.excluded_dirs.join("; ")),
        prov_calculator: !disabled.contains("calculator"),
        prov_clipboard: !disabled.contains("clipboard"),
        prov_window_commands: !disabled.contains("window_commands"),
        prov_quicklinks: !disabled.contains("quicklinks"),
        prov_snippets: !disabled.contains("snippets"),
        prov_system_commands: !disabled.contains("system_commands"),
        prov_open_windows: !disabled.contains("windows_open"),

        ai_provider: provider_index_from_str(&settings.ai_backend),
        ai_model: SharedString::from(settings.ai_model),
        ai_base_url: SharedString::from(settings.ai_base_url),
        ai_system_prompt: SharedString::from(settings.ai_system_prompt),
        ai_has_api_key: has_api_key_for_provider(&settings.ai_backend),

        app_version: SharedString::from(env!("CARGO_PKG_VERSION")),
        data_dir_path: SharedString::from(Storage::data_dir().to_string_lossy().to_string()),

        kb_toggle_actions: SharedString::from(settings.keybinds.toggle_actions),
        kb_open_settings: SharedString::from(settings.keybinds.open_settings),
        kb_cycle_file_filter: SharedString::from(settings.keybinds.cycle_file_filter),
        kb_toggle_favorite: SharedString::from(settings.keybinds.toggle_favorite),
        kb_assign_hotkey: SharedString::from(settings.keybinds.assign_hotkey),
        kb_run_admin: SharedString::from(settings.keybinds.run_admin),
        kb_reveal_in_explorer: SharedString::from(settings.keybinds.reveal_in_explorer),
        kb_copy_path: SharedString::from(settings.keybinds.copy_path),
        kb_open_in_terminal: SharedString::from(settings.keybinds.open_in_terminal),
        kb_show_in_files: SharedString::from(settings.keybinds.show_in_files),
        kb_delete_item: SharedString::from(settings.keybinds.delete_item),
        kb_pin_item: SharedString::from(settings.keybinds.pin_item),
        kb_close_window: SharedString::from(settings.keybinds.close_window),
        kb_quit_app: SharedString::from(settings.keybinds.quit_app),
    }
}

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
        p.aliases = settings.aliases.clone();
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

pub fn resolve_item_title_and_kind(rt: &Arc<SharedRuntime>, id: &str) -> (String, String) {
    if let Some(name) = rt.apps.find_name_by_id(id) {
        return (name, "Application".into());
    }
    let known = match id {
        "mode:clipboard" => Some(("Clipboard History", "Command")),
        "mode:files" => Some(("Search Files", "Command")),
        "mode:window_mgr" => Some(("Window Management", "Command")),
        "mode:kill_process" => Some(("Kill Process", "Command")),
        "mode:snippets" => Some(("Snippets", "Command")),
        "mode:quicklinks" => Some(("Quicklinks", "Command")),
        "mode:ai_chat" => Some(("Ask AI", "Command")),
        "sys:settings" => Some(("Wincast Settings", "Command")),
        "sys:lock" => Some(("Lock Screen", "System")),
        "sys:sleep" => Some(("Sleep", "System")),
        "sys:toggle_theme" => Some(("Toggle Dark / Light Mode", "System")),
        "sys:media_play_pause" => Some(("Play / Pause Media", "System")),
        "sys:media_next" => Some(("Next Track", "System")),
        "sys:media_prev" => Some(("Previous Track", "System")),
        "sys:volume_mute" => Some(("Mute / Unmute Volume", "System")),
        "sys:task_manager" => Some(("Open Task Manager", "System")),
        "wm:left_half" => Some(("Window: Left Half", "Window")),
        "wm:right_half" => Some(("Window: Right Half", "Window")),
        "wm:top_half" => Some(("Window: Top Half", "Window")),
        "wm:bottom_half" => Some(("Window: Bottom Half", "Window")),
        "wm:first_third" => Some(("Window: First Third", "Window")),
        "wm:center_third" => Some(("Window: Center Third", "Window")),
        "wm:last_third" => Some(("Window: Last Third", "Window")),
        "wm:first_two_thirds" => Some(("Window: First Two Thirds", "Window")),
        "wm:last_two_thirds" => Some(("Window: Last Two Thirds", "Window")),
        "wm:center_70" => Some(("Window: Center (70%)", "Window")),
        "wm:maximize" => Some(("Window: Maximize", "Window")),
        "wm:next_monitor" => Some(("Window: Next Monitor", "Window")),
        "wm:prev_monitor" => Some(("Window: Previous Monitor", "Window")),
        "wm:next_desktop" => Some(("Desktop: Next Desktop", "Desktop")),
        "wm:prev_desktop" => Some(("Desktop: Previous Desktop", "Desktop")),
        "wm:new_desktop" => Some(("Desktop: New Desktop", "Desktop")),
        "wm:close_desktop" => Some(("Desktop: Close Desktop", "Desktop")),
        "wm:move_next_desktop" => Some(("Desktop: Move Window to Next", "Desktop")),
        "wm:move_prev_desktop" => Some(("Desktop: Move Window to Previous", "Desktop")),
        _ => None,
    };
    if let Some((t, k)) = known {
        return (t.to_string(), k.to_string());
    }
    if let Ok(storage) = rt.storage.lock() {
        let ql_id = crate::providers::quicklinks::decode_quicklink_item_id(id).unwrap_or(id);
        if let Ok(list) = storage.list_quicklinks()
            && let Some(q) = list.into_iter().find(|q| q.id == ql_id)
        {
            return (q.name, "Quicklink".into());
        }
        let sn_id = id.strip_prefix("snippet:").unwrap_or(id);
        if let Ok(list) = storage.list_snippets()
            && let Some(s) = list.into_iter().find(|s| s.id == sn_id)
        {
            return (s.name, "Snippet".into());
        }
    }
    (id.to_string(), "Item".into())
}

pub fn refresh_settings_lists(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    let settings = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let fav_rows: Vec<UiFavoriteItem> = settings
        .favorites
        .iter()
        .map(|id| {
            let (title, kind) = resolve_item_title_and_kind(rt, id);
            UiFavoriteItem {
                id: SharedString::from(id.as_str()),
                title: SharedString::from(title),
                kind: SharedString::from(kind),
            }
        })
        .collect();
    win.set_settings_favorites(ModelRc::new(VecModel::from(fav_rows)));

    let mut alias_rows: Vec<UiAliasItem> = settings
        .aliases
        .iter()
        .map(|(item_id, alias)| {
            let (title, _) = resolve_item_title_and_kind(rt, item_id);
            UiAliasItem {
                item_id: SharedString::from(item_id.as_str()),
                title: SharedString::from(title),
                alias: SharedString::from(alias.as_str()),
            }
        })
        .collect();
    alias_rows.sort_by(|a, b| a.alias.as_str().cmp(b.alias.as_str()));
    win.set_settings_aliases(ModelRc::new(VecModel::from(alias_rows)));

    let (hotkeys, quicklinks, snippets) = {
        let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        (
            storage.list_hotkeys().unwrap_or_default(),
            storage.list_quicklinks().unwrap_or_default(),
            storage.list_snippets().unwrap_or_default(),
        )
    };

    let hk_rows: Vec<UiGlobalHotkeyItem> = hotkeys
        .into_iter()
        .map(|b| {
            let (title, _) = resolve_item_title_and_kind(rt, &b.target_id);
            UiGlobalHotkeyItem {
                id: SharedString::from(b.id),
                target_type: SharedString::from(b.target_type),
                target_id: SharedString::from(b.target_id),
                title: SharedString::from(title),
                shortcut: SharedString::from(b.display),
            }
        })
        .collect();
    win.set_settings_global_hotkeys(ModelRc::new(VecModel::from(hk_rows)));

    let ql_rows: Vec<UiQuicklinkItem> = quicklinks
        .into_iter()
        .map(|q| UiQuicklinkItem {
            id: SharedString::from(q.id),
            name: SharedString::from(q.name),
            keyword: SharedString::from(q.keyword),
            template: SharedString::from(q.template),
        })
        .collect();
    win.set_settings_quicklinks(ModelRc::new(VecModel::from(ql_rows)));

    let sn_rows: Vec<UiSnippetItem> = snippets
        .into_iter()
        .map(|s| UiSnippetItem {
            id: SharedString::from(s.id),
            name: SharedString::from(s.name),
            keyword: SharedString::from(s.keyword),
            body: SharedString::from(s.body),
        })
        .collect();
    win.set_settings_snippets(ModelRc::new(VecModel::from(sn_rows)));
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
    win.set_recording_keybind(SharedString::from(format!(
        "global:{target_type}:{target_id}"
    )));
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

fn parse_roots_input(raw: &str) -> Vec<String> {
    raw.split(['\n', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn parse_excludes_input(raw: &str) -> Vec<String> {
    raw.split(['\n', ',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn open_folder_in_explorer(path: &std::path::Path, target_monitor: isize) -> anyhow::Result<()> {
    let _ = std::fs::create_dir_all(path);
    open_on_monitor(&path.to_string_lossy(), target_monitor)
        .map_err(|_| anyhow::anyhow!("Could not open {}", path.display()))
}

fn general_settings(prev: &AppSettings, incoming: &UiSettingsState) -> (AppSettings, bool) {
    let mut next = prev.clone();
    if incoming.hotkey_preset >= 0 {
        let hk_label = hotkey_label_from_index(incoming.hotkey_preset);
        next.apply_hotkey_preset(hk_label);
    }

    next.monitor_preference = match incoming.preferred_monitor {
        1 => MonitorPreference::MouseCursor,
        2 => MonitorPreference::Primary,
        _ => MonitorPreference::FocusedWindow,
    };
    next.reset_on_hide = incoming.reset_query_on_hide;
    next.clipboard_enabled = incoming.clipboard_enabled;
    next.clipboard_max_items = (incoming.clipboard_max_items.max(10)) as usize;

    next.theme_mode = match incoming.theme_mode {
        1 => ThemeMode::Dark,
        2 => ThemeMode::Light,
        _ => ThemeMode::System,
    };
    next.window_size = match incoming.window_size_preset {
        0 => WindowSizePreset::Compact,
        2 => WindowSizePreset::Large,
        _ => WindowSizePreset::Default,
    };
    next.surface_opacity = match incoming.surface_opacity_mode {
        0 => SurfaceOpacity::Frosted,
        2 => SurfaceOpacity::Solid,
        _ => SurfaceOpacity::Balanced,
    };
    next.accent_preset = (incoming.accent_preset.clamp(0, 5)) as u8;
    next.compact_density = incoming.compact_density;
    next.simple_mode = incoming.simple_mode;
    next.show_root_preview = incoming.show_root_preview;
    next.show_favorites_dock = incoming.show_favorites_dock;
    next.show_quick_ai_hint = incoming.show_quick_ai_hint;

    next.root_include_files = incoming.root_include_files;
    next.root_max_files = (incoming.root_max_files.clamp(1, 25)) as usize;
    next.enable_live_currency_rates = incoming.live_currency_enabled;

    let toggles = [
        ("calculator", incoming.prov_calculator),
        ("clipboard", incoming.prov_clipboard),
        ("window_commands", incoming.prov_window_commands),
        ("quicklinks", incoming.prov_quicklinks),
        ("snippets", incoming.prov_snippets),
        ("system_commands", incoming.prov_system_commands),
        ("windows_open", incoming.prov_open_windows),
    ];
    next.disabled_providers
        .retain(|id| !toggles.iter().any(|(managed, _)| id == managed));
    next.disabled_providers.extend(
        toggles
            .into_iter()
            .filter(|(_, enabled)| !*enabled)
            .map(|(id, _)| id.to_owned()),
    );

    let new_provider = provider_str_from_index(incoming.ai_provider);
    let prev_provider = provider_str_from_index(provider_index_from_str(&prev.ai_backend));
    let provider_changed = new_provider != prev_provider;
    if provider_changed {
        let (default_model, default_endpoint) =
            default_model_and_endpoint_for_provider(new_provider);
        next.ai_backend = new_provider.into();
        next.ai_model = default_model.into();
        next.ai_base_url = default_endpoint.into();
    }

    (next, provider_changed)
}

pub fn wire_settings_callbacks(
    app: &AppWindow,
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
) {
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
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_changed(move |incoming| {
            let Some(win) = w.upgrade() else { return };
            let prev = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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

            let saved_settings = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_record_keybind(move |id, chord| {
            let Some(win) = w.upgrade() else { return };
            let id_str = id.as_str();

            if id_str == "launcher_hotkey" {
                let Some((mods, vk, display)) = parse_global_hotkey(chord.as_str()) else {
                    flash_settings_status(
                        &ui,
                        &w,
                        &win,
                        "Global hotkey requires Ctrl/Alt/Win + key or F1–F12",
                    );
                    return;
                };
                let mut next = rt
                    .settings
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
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
                return;
            }

            if let Some(rest) = id_str.strip_prefix("global:") {
                let Some((target_type, target_id)) = rest.split_once(':') else {
                    return;
                };
                let Some((mods, vk, display)) = parse_global_hotkey(chord.as_str()) else {
                    flash_settings_status(
                        &ui,
                        &w,
                        &win,
                        "Global hotkey requires Ctrl/Alt/Win + key or F1–F12",
                    );
                    return;
                };
                let target_id = if target_type == "quicklink" {
                    quicklink_hotkey_id(target_id)
                } else {
                    target_id.to_owned()
                };
                let (numeric_id, save_res) = {
                    let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                    let existing = storage.list_hotkeys().unwrap_or_default();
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
                        display: display.clone(),
                    };
                    (chosen_id, storage.upsert_hotkey(&binding))
                };
                if let Err(err) = save_res {
                    show_toast(&ui, &w, &win, &format!("Save failed: {err}"), true);
                    return;
                }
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

            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_settings_reset_keybind(move |id| {
            let Some(win) = w.upgrade() else { return };
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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
            let mut next = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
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

#[cfg(test)]
mod tests;
