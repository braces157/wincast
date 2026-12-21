use super::hotkeys_library::RecordingTarget;
use super::projection::{general_settings, hotkey_index_from_label};
use super::provider_index_from_str;
use crate::UiSettingsState;
use crate::core::settings::{AppSettings, parse_global_hotkey};

#[test]
fn settings_roundtrip_preserves_custom_hotkey_and_provider_defaults() {
    let (mods, vk, label) = parse_global_hotkey("Ctrl+Alt+J").unwrap();
    let prev = AppSettings {
        hotkey_label: label.clone(),
        hotkey_modifiers: mods,
        hotkey_vk: vk,
        ai_backend: "ollama".into(),
        ..AppSettings::default()
    };
    let incoming = UiSettingsState {
        hotkey_preset: hotkey_index_from_label(&label),
        ai_provider: provider_index_from_str("deepseek"),
        ..Default::default()
    };
    assert_eq!(incoming.hotkey_preset, -1);
    let (next, changed) = general_settings(&prev, &incoming);
    assert!(changed);
    assert_eq!(
        (next.hotkey_label, next.hotkey_modifiers, next.hotkey_vk),
        (label, mods, vk)
    );
    assert_eq!(next.ai_backend, "deepseek");
    assert_eq!(next.ai_model, "deepseek-chat");
    assert_eq!(next.ai_base_url, "https://api.deepseek.com/v1");
}

#[test]
fn appearance_roundtrip_keeps_saved_ai_and_index_values_separate_from_drafts() {
    let prev = AppSettings {
        ai_backend: "openai".into(),
        ai_model: "my model".into(),
        ai_base_url: "https://example.test".into(),
        indexed_roots: vec![r"C:\Saved".into()],
        ..AppSettings::default()
    };
    let incoming = UiSettingsState {
        hotkey_preset: 1,
        ai_provider: provider_index_from_str(&prev.ai_backend),
        ai_model: "draft".into(),
        indexed_folders: r"C:\Draft".into(),
        accent_preset: 5,
        ..Default::default()
    };
    let (next, changed) = general_settings(&prev, &incoming);
    assert!(!changed);
    assert_eq!(next.ai_model, prev.ai_model);
    assert_eq!(next.ai_base_url, prev.ai_base_url);
    assert_eq!(next.indexed_roots, prev.indexed_roots);
    assert_eq!(next.accent_preset, 5);
    assert_eq!(next.hotkey_label, "Ctrl+Space");
}

#[test]
fn general_settings_save_preserves_unmanaged_disabled_providers() {
    let prev = AppSettings {
        disabled_providers: vec!["scripts".into(), "calculator".into(), "extension".into()],
        ..Default::default()
    };
    let incoming = UiSettingsState {
        prov_calculator: true,
        prov_clipboard: false,
        prov_window_commands: true,
        prov_quicklinks: true,
        prov_snippets: true,
        prov_system_commands: true,
        prov_open_windows: true,
        ..Default::default()
    };
    let (next, _) = general_settings(&prev, &incoming);
    assert_eq!(
        next.disabled_providers,
        ["scripts", "extension", "clipboard"]
    );
    assert_eq!(
        general_settings(&next, &incoming).0.disabled_providers,
        next.disabled_providers
    );
}

#[test]
fn recording_targets_roundtrip_ids_with_colons() {
    for input in [
        "launcher_hotkey",
        "global:command:mode:files",
        "global:quicklink:quicklink:docs\x1f",
        "toggle_actions",
    ] {
        assert_eq!(RecordingTarget::parse(input).unwrap().label(), input);
    }
    assert_eq!(RecordingTarget::parse("global:app"), None);
    assert_eq!(RecordingTarget::parse("global:app:"), None);
}
