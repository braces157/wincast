use crate::UiSettingsState;
use crate::app_state::SharedRuntime;
use crate::core::settings::{
    AppSettings, MonitorPreference, SurfaceOpacity, ThemeMode, WindowSizePreset,
};
use crate::core::storage::Storage;
use crate::extensions::ai_chat::{AiBackend, AiConfig, load_api_key};
use crate::indexer::format_count;
use crate::platform::startup::{
    is_current_process_elevated, is_elevated_startup_task_enabled, is_launch_at_startup_enabled,
};
use slint::SharedString;
use std::collections::HashSet;
use std::sync::Arc;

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
        "openai" | "custom" => ("gpt-4o-mini", "https://api.openai.com/v1/chat/completions"),
        "anthropic" => (
            "claude-3-5-sonnet-latest",
            "https://api.anthropic.com/v1/messages",
        ),
        "gemini" => (
            "gemini-2.0-flash",
            "https://generativelanguage.googleapis.com",
        ),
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

pub(super) fn hotkey_index_from_label(label: &str) -> i32 {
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
    let settings = rt.settings_snapshot();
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
        run_as_admin: settings.run_as_admin || is_elevated_startup_task_enabled(),
        is_running_as_admin: is_current_process_elevated(),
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
        data_dir_path: SharedString::from(Storage::data_dir().to_string_lossy().as_ref()),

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

pub(super) fn parse_roots_input(raw: &str) -> Vec<String> {
    raw.split(['\n', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub(super) fn parse_excludes_input(raw: &str) -> Vec<String> {
    raw.split(['\n', ',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub(super) fn general_settings(
    prev: &AppSettings,
    incoming: &UiSettingsState,
) -> (AppSettings, bool) {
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
    next.clipboard_max_items = incoming.clipboard_max_items.max(10) as usize;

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
    next.accent_preset = incoming.accent_preset.clamp(0, 5) as u8;
    next.compact_density = incoming.compact_density;
    next.simple_mode = incoming.simple_mode;
    next.show_root_preview = incoming.show_root_preview;
    next.show_favorites_dock = incoming.show_favorites_dock;
    next.show_quick_ai_hint = incoming.show_quick_ai_hint;

    next.root_include_files = incoming.root_include_files;
    next.root_max_files = incoming.root_max_files.clamp(1, 25) as usize;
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
