use super::*;
use crate::core::storage::Storage;
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_CONTROL, MOD_SHIFT};

#[test]
fn mixed_invalid_fields_preserve_valid_siblings() {
    let storage = Storage::open_in_memory().unwrap();
    storage
        .set_setting(LEGACY_LIVE_CURRENCY_KEY, "true")
        .unwrap();
    storage
        .set_setting(
            SETTINGS_KEY,
            r#"{
        "enable_live_currency_rates": "bad", "theme_mode": 7,
        "simple_mode": true, "root_max_files": 99, "accent_preset": 6,
        "favorites": ["one", "", "one", "two"],
        "keybinds": {"copy_path": 42, "run_admin": "ctrl+shift+r"}
    }"#,
        )
        .unwrap();
    let settings = AppSettings::load(&storage);
    let defaults = AppSettings::default();
    assert!(settings.enable_live_currency_rates && settings.simple_mode);
    assert_eq!(settings.theme_mode, defaults.theme_mode);
    assert_eq!(settings.keybinds.copy_path, defaults.keybinds.copy_path);
    assert_eq!(settings.keybinds.run_admin, "Ctrl+Shift+R");
    assert_eq!(settings.favorites, ["one", "two"]);
    assert_eq!((settings.root_max_files, settings.accent_preset), (25, 0));
    settings.save(&storage).unwrap();
    assert_eq!(
        storage.get_setting(SETTINGS_KEY).unwrap().unwrap(),
        serde_json::to_string(&settings).unwrap()
    );
    storage
        .set_setting(LEGACY_LIVE_CURRENCY_KEY, "false")
        .unwrap();
    assert!(AppSettings::load(&storage).enable_live_currency_rates);
}

#[test]
fn settings_roundtrip_and_legacy_currency_sync() {
    let storage = Storage::open_in_memory().unwrap();
    let mut settings = AppSettings::default();
    assert!(settings.apply_hotkey_preset("Ctrl+Shift+Space"));
    settings.launch_at_startup = true;
    settings.monitor_preference = MonitorPreference::MouseCursor;
    settings.theme_mode = ThemeMode::Dark;
    settings.window_size = WindowSizePreset::Large;
    settings.surface_opacity = SurfaceOpacity::Frosted;
    settings.accent_preset = 3;
    settings.compact_density = true;
    settings.simple_mode = true;
    settings.show_root_preview = false;
    settings.show_favorites_dock = false;
    settings.clipboard_enabled = false;
    settings.clipboard_max_items = 120;
    settings.root_include_files = false;
    settings.root_max_files = 8;
    settings.enable_live_currency_rates = false;
    settings.disabled_providers = vec!["scripts".into()];
    settings.indexed_roots = vec![r"D:\Projects".into()];
    settings.excluded_dirs = vec!["vendor".into()];
    settings.ai_backend = "openai".into();
    settings.ai_model = "gpt-4o-mini".into();
    settings.ai_base_url = "https://api.openai.com/v1/chat/completions".into();
    settings.ai_system_prompt = "Answer briefly.".into();

    settings.save(&storage).unwrap();

    let loaded = AppSettings::load(&storage);
    assert_eq!(loaded, settings);
    assert_eq!(
        storage
            .get_setting(LEGACY_LIVE_CURRENCY_KEY)
            .unwrap()
            .as_deref(),
        Some("false")
    );
}

#[test]
fn parse_hotkey_presets_valid_and_invalid() {
    assert_eq!(
        parse_hotkey_preset("Alt+Space"),
        Some(((MOD_ALT | MOD_NOREPEAT).0, u32::from(VK_SPACE.0)))
    );
    assert_eq!(
        parse_hotkey_preset("Ctrl+Space"),
        Some(((MOD_CONTROL | MOD_NOREPEAT).0, u32::from(VK_SPACE.0)))
    );
    assert_eq!(
        parse_hotkey_preset("Ctrl+Shift+Space"),
        Some((
            (MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT).0,
            u32::from(VK_SPACE.0)
        ))
    );
    assert_eq!(
        parse_hotkey_preset("Ctrl+Alt+Space"),
        Some((
            (MOD_CONTROL | MOD_ALT | MOD_NOREPEAT).0,
            u32::from(VK_SPACE.0)
        ))
    );
    assert_eq!(
        parse_hotkey_preset("Alt+Q"),
        Some(((MOD_ALT | MOD_NOREPEAT).0, u32::from(b'Q')))
    );
    assert_eq!(parse_hotkey_preset("F24"), Some((MOD_NOREPEAT.0, 0x87)));
    assert_eq!(parse_hotkey_preset(""), None);
    assert_eq!(parse_hotkey_preset("Space"), None);
    assert_eq!(parse_hotkey_preset("Alt+"), None);
    assert_eq!(parse_hotkey_preset("Alt+Q+W"), None);
    assert_eq!(parse_hotkey_preset("Alt+UnknownKey"), None);
}

#[test]
fn partial_json_deserializes_with_defaults_and_legacy_fallback() {
    let storage = Storage::open_in_memory().unwrap();
    storage
        .set_setting(LEGACY_LIVE_CURRENCY_KEY, "false")
        .unwrap();
    let initial = AppSettings::load(&storage);
    assert!(!initial.enable_live_currency_rates);
    assert_eq!(initial.window_size, WindowSizePreset::Default);

    storage
        .set_setting(
            SETTINGS_KEY,
            r#"{"theme_mode":"light","clipboard_max_items":3,"accent_preset":99}"#,
        )
        .unwrap();
    let partial = AppSettings::load(&storage);
    assert_eq!(partial.theme_mode, ThemeMode::Light);
    assert_eq!(partial.clipboard_max_items, 10);
    assert_eq!(partial.accent_preset, 0);
    assert!(!partial.simple_mode);
    assert!(partial.show_root_preview);
    assert!(partial.show_favorites_dock);
    assert_eq!(partial.hotkey_label, "Alt+Space");
    assert_eq!(partial.keybinds, Keybinds::default());
}

#[test]
fn keybinds_format_normalize_set_and_reset() {
    assert_eq!(
        format_keybind_display("ctrl+shift+return").as_deref(),
        Some("Ctrl+Shift+Enter")
    );
    assert_eq!(
        format_keybind_display("alt+return").as_deref(),
        Some("Alt+Enter")
    );
    assert_eq!(
        format_keybind_display("shift+return").as_deref(),
        Some("Shift+Enter")
    );
    assert_eq!(format_keybind_display("ctrl+,").as_deref(), Some("Ctrl+,"));
    assert_eq!(format_keybind_display("f4").as_deref(), Some("F4"));
    assert_eq!(format_keybind_display("tab").as_deref(), Some("Tab"));
    assert_eq!(
        format_keybind_display("shift+tab").as_deref(),
        Some("Shift+Tab")
    );
    assert_eq!(format_keybind_display("delete").as_deref(), Some("Del"));
    assert_eq!(format_keybind_display("insert").as_deref(), Some("Insert"));
    assert_eq!(format_keybind_display("a"), None);
    assert_eq!(format_keybind_display("shift+a"), None);
    assert_eq!(format_keybind_display("return"), None);

    let mut kb = Keybinds::default();
    assert!(kb.set_by_id("run_admin", "alt+return"));
    assert_eq!(kb.shortcut_for_action("run_admin"), Some("Alt+Enter"));
    assert!(kb.set_by_id("toggle_actions", "tab"));
    assert_eq!(kb.toggle_actions, "Tab");
    assert!(kb.reset_by_id("run_admin"));
    assert_eq!(kb.run_admin, "Ctrl+Shift+Enter");
    assert!(kb.reset_by_id("all"));
    assert_eq!(kb, Keybinds::default());
}

#[test]
fn simple_mode_target_geometry_anchors_to_full_height() {
    let mut settings = AppSettings::default();
    assert_eq!(
        settings.target_geometry(true, true, false, false),
        (920, 580, 580)
    );
    assert_eq!(
        settings.target_geometry(true, false, false, false),
        (920, 580, 580)
    );

    settings.simple_mode = true;
    // Root empty -> collapsed bar anchored to full preset height
    assert_eq!(
        settings.target_geometry(true, true, false, false),
        (720, 56, 580)
    );
    // Root typing -> single-column list anchored to same full preset height
    assert_eq!(
        settings.target_geometry(true, false, false, false),
        (720, 480, 580)
    );
    // Settings, sub-modes, and AI panel expand to full preset size
    assert_eq!(
        settings.target_geometry(true, true, true, false),
        (920, 580, 580)
    );
    assert_eq!(
        settings.target_geometry(false, true, false, false),
        (920, 580, 580)
    );
    assert_eq!(
        settings.target_geometry(true, false, false, true),
        (920, 580, 580)
    );

    settings.window_size = WindowSizePreset::Compact;
    assert_eq!(
        settings.target_geometry(true, true, false, false),
        (640, 56, 490)
    );
    assert_eq!(
        settings.target_geometry(true, false, false, false),
        (640, 440, 490)
    );

    settings.window_size = WindowSizePreset::Large;
    assert_eq!(
        settings.target_geometry(true, true, false, false),
        (820, 56, 640)
    );
    assert_eq!(
        settings.target_geometry(true, false, false, false),
        (820, 540, 640)
    );
}

#[test]
fn clipboard_excluded_apps_and_bump_on_paste() {
    let storage = Storage::open_in_memory().unwrap();
    let mut settings = AppSettings::default();
    assert!(settings.clipboard_bump_on_paste);
    assert!(settings.clipboard_excluded_apps.is_empty());
    assert!(!settings.is_clipboard_app_excluded(Some("KeePass.exe")));
    assert!(!settings.is_clipboard_app_excluded(None));

    settings.clipboard_excluded_apps = vec![
        " KeePass.EXE ".into(),
        "".into(),
        "   ".into(),
        "1Password".into(),
    ];
    settings.clipboard_bump_on_paste = false;
    assert!(settings.is_clipboard_app_excluded(Some("keepass")));
    assert!(settings.is_clipboard_app_excluded(Some("KeePass.exe")));
    assert!(settings.is_clipboard_app_excluded(Some("1password.exe")));
    assert!(settings.is_clipboard_app_excluded(Some("1Password")));
    assert!(!settings.is_clipboard_app_excluded(Some("Code.exe")));
    assert!(!settings.is_clipboard_app_excluded(Some("   ")));
    assert!(!settings.is_clipboard_app_excluded(None));

    settings.save(&storage).unwrap();
    let loaded = AppSettings::load(&storage);
    assert!(!loaded.clipboard_bump_on_paste);
    assert_eq!(
        loaded.clipboard_excluded_apps,
        vec!["KeePass.EXE", "1Password"]
    );
}

#[test]
fn clipboard_retention_and_image_budget_defaults_and_clamping() {
    let storage = Storage::open_in_memory().unwrap();
    let defaults = AppSettings::default();
    assert_eq!(defaults.clipboard_retention_days, 30);
    assert_eq!(defaults.clipboard_max_image_mb, 250);

    // Partial JSON without the new fields falls back to defaults.
    storage
        .set_setting(SETTINGS_KEY, r#"{"clipboard_max_items":100}"#)
        .unwrap();
    let from_partial = AppSettings::load(&storage);
    assert_eq!(from_partial.clipboard_retention_days, 30);
    assert_eq!(from_partial.clipboard_max_image_mb, 250);

    // Upper-bound clamping on save/load.
    let high = AppSettings {
        clipboard_retention_days: 9_999,
        clipboard_max_image_mb: 10_000,
        ..Default::default()
    };
    high.save(&storage).unwrap();
    let loaded_high = AppSettings::load(&storage);
    assert_eq!(loaded_high.clipboard_retention_days, 3_650);
    assert_eq!(loaded_high.clipboard_max_image_mb, 4_096);

    // Zero is preserved (never expire / unlimited).
    let zero = AppSettings {
        clipboard_retention_days: 0,
        clipboard_max_image_mb: 0,
        ..Default::default()
    };
    zero.save(&storage).unwrap();
    let loaded_zero = AppSettings::load(&storage);
    assert_eq!(loaded_zero.clipboard_retention_days, 0);
    assert_eq!(loaded_zero.clipboard_max_image_mb, 0);
}

#[test]
fn default_keybinds_are_normalized_and_conflict_free() {
    let kb = Keybinds::default();
    let all = [
        ("toggle_actions", &kb.toggle_actions),
        ("open_settings", &kb.open_settings),
        ("cycle_file_filter", &kb.cycle_file_filter),
        ("toggle_favorite", &kb.toggle_favorite),
        ("assign_hotkey", &kb.assign_hotkey),
        ("run_admin", &kb.run_admin),
        ("reveal_in_explorer", &kb.reveal_in_explorer),
        ("copy_path", &kb.copy_path),
        ("open_in_terminal", &kb.open_in_terminal),
        ("show_in_files", &kb.show_in_files),
        ("delete_item", &kb.delete_item),
        ("pin_item", &kb.pin_item),
        ("close_window", &kb.close_window),
        ("quit_app", &kb.quit_app),
    ];
    let mut seen = std::collections::HashMap::new();
    for (name, chord) in all {
        assert!(
            !chord.is_empty(),
            "default keybind {name} must not be empty"
        );
        let normalized = normalize_keybind(chord);
        assert!(
            !normalized.is_empty(),
            "default keybind {name}={chord:?} is invalid"
        );
        let display = format_keybind_display(chord)
            .unwrap_or_else(|| panic!("default keybind {name}={chord:?} failed display format"));
        assert_eq!(
            &display, chord,
            "default keybind {name} should use canonical display form ({display})"
        );
        if let Some(prev) = seen.insert(normalized.clone(), name) {
            panic!("default keybind conflict: {prev} and {name} both bind {normalized}");
        }
    }
}

#[test]
fn window_size_presets_match_launcher_size_dimensions() {
    for preset in [
        WindowSizePreset::Compact,
        WindowSizePreset::Default,
        WindowSizePreset::Large,
    ] {
        assert_eq!(
            preset.dimensions(),
            preset.to_launcher_size().logical_dimensions(),
            "WindowSizePreset::{preset:?} drifted from LauncherSize"
        );
    }
}

#[test]
fn reorder_dock_favorites_reorders_without_unnecessary_starter_promotion() {
    let mut settings = AppSettings {
        favorites: vec!["app:a".into(), "app:b".into()],
        ..Default::default()
    };
    let visible: Vec<String> = vec![
        "app:a".into(),
        "app:b".into(),
        "mode:ai_chat".into(),
        "mode:files".into(),
        "mode:clipboard".into(),
    ];

    // Swap two favorites -> starters stay unpromoted.
    assert!(settings.reorder_dock_favorites(&visible, 1, 0));
    assert_eq!(settings.favorites, vec!["app:b", "app:a"]);

    // Drag a starter to slot 0 -> only that starter is promoted.
    let visible2: Vec<String> = vec![
        "app:b".into(),
        "app:a".into(),
        "mode:ai_chat".into(),
        "mode:files".into(),
        "mode:clipboard".into(),
    ];
    assert!(settings.reorder_dock_favorites(&visible2, 4, 0));
    assert_eq!(settings.favorites, vec!["mode:clipboard", "app:b", "app:a"]);

    // Drag a favorite past a starter -> materializes prefix needed to hold its slot.
    let visible3: Vec<String> = vec![
        "mode:clipboard".into(),
        "app:b".into(),
        "app:a".into(),
        "mode:ai_chat".into(),
        "mode:files".into(),
    ];
    assert!(settings.reorder_dock_favorites(&visible3, 0, 3));
    assert_eq!(
        settings.favorites,
        vec!["app:b", "app:a", "mode:ai_chat", "mode:clipboard"]
    );

    // Preserves overflow favorites beyond the 5 visible dock slots.
    let mut overflow = AppSettings {
        favorites: vec![
            "f1".into(),
            "f2".into(),
            "f3".into(),
            "f4".into(),
            "f5".into(),
            "f6".into(),
        ],
        ..Default::default()
    };
    let vis_overflow: Vec<String> = vec![
        "f1".into(),
        "f2".into(),
        "f3".into(),
        "f4".into(),
        "f5".into(),
    ];
    assert!(overflow.reorder_dock_favorites(&vis_overflow, 0, 2));
    assert_eq!(overflow.favorites, vec!["f2", "f3", "f1", "f4", "f5", "f6"]);

    // No-op on same index or out-of-bounds.
    assert!(!overflow.reorder_dock_favorites(&vis_overflow, 2, 2));
    assert!(!overflow.reorder_dock_favorites(&vis_overflow, 9, 0));
}
