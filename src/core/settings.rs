use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_SPACE,
};

use crate::core::storage::Storage;
use crate::platform::window_host::{BackdropMode, LauncherSize, MonitorTarget};

pub const SETTINGS_KEY: &str = "app_settings_v1";
pub const LEGACY_LIVE_CURRENCY_KEY: &str = "enable_live_currency_rates";
pub const SIMPLE_COLLAPSED_HEIGHT: i32 = 56;

pub const HOTKEY_PRESETS: &[&str] = &[
    "Alt+Space",
    "Ctrl+Space",
    "Ctrl+Shift+Space",
    "Ctrl+Alt+Space",
    "Alt+Q",
    "Alt+S",
    "Ctrl+Shift+K",
    "Win+Shift+Space",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorPreference {
    #[default]
    FocusedWindow,
    MouseCursor,
    Primary,
}

impl MonitorPreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FocusedWindow => "focused_window",
            Self::MouseCursor => "mouse_cursor",
            Self::Primary => "primary",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mouse_cursor" | "mouse" | "cursor" => Self::MouseCursor,
            "primary" | "main" => Self::Primary,
            _ => Self::FocusedWindow,
        }
    }

    pub fn to_monitor_target(self) -> MonitorTarget {
        match self {
            Self::FocusedWindow => MonitorTarget::FocusedWindow,
            Self::MouseCursor => MonitorTarget::MouseCursor,
            Self::Primary => MonitorTarget::Primary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::System,
        }
    }

    pub fn resolve_dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Dark => true,
            Self::Light => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSizePreset {
    Compact,
    #[default]
    Default,
    Large,
}

impl WindowSizePreset {
    pub fn dimensions(self) -> (i32, i32) {
        match self {
            Self::Compact => (780, 490),
            Self::Default => (920, 580),
            Self::Large => (1040, 640),
        }
    }

    pub fn simple_dimensions(self) -> (i32, i32) {
        match self {
            Self::Compact => (640, 440),
            Self::Default => (720, 480),
            Self::Large => (820, 540),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Default => "default",
            Self::Large => "large",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" | "small" => Self::Compact,
            "large" | "big" => Self::Large,
            _ => Self::Default,
        }
    }

    pub fn to_launcher_size(self) -> LauncherSize {
        match self {
            Self::Compact => LauncherSize::Compact,
            Self::Default => LauncherSize::Default,
            Self::Large => LauncherSize::Large,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceOpacity {
    Frosted,
    #[default]
    Balanced,
    Solid,
}

impl SurfaceOpacity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Frosted => "frosted",
            Self::Balanced => "balanced",
            Self::Solid => "solid",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "frosted" | "acrylic" => Self::Frosted,
            "solid" | "opaque" => Self::Solid,
            _ => Self::Balanced,
        }
    }

    pub fn to_backdrop_mode(self) -> BackdropMode {
        match self {
            Self::Frosted => BackdropMode::Acrylic,
            Self::Balanced => BackdropMode::Mica,
            Self::Solid => BackdropMode::Solid,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keybinds {
    // Launcher & navigation
    pub toggle_actions: String,
    pub open_settings: String,
    pub cycle_file_filter: String,
    pub toggle_favorite: String,
    pub assign_hotkey: String,
    // App & file actions
    pub run_admin: String,
    pub reveal_in_explorer: String,
    pub copy_path: String,
    pub open_in_terminal: String,
    pub show_in_files: String,
    pub delete_item: String,
    // Clipboard & window actions
    pub pin_item: String,
    pub close_window: String,
    pub quit_app: String,
}

impl Default for Keybinds {
    fn default() -> Self {
        Self {
            toggle_actions: "Ctrl+K".into(),
            open_settings: "Ctrl+,".into(),
            cycle_file_filter: "Ctrl+F".into(),
            toggle_favorite: "Ctrl+D".into(),
            assign_hotkey: "Ctrl+H".into(),
            run_admin: "Ctrl+Shift+Enter".into(),
            reveal_in_explorer: "Ctrl+E".into(),
            copy_path: "Ctrl+Shift+C".into(),
            open_in_terminal: "Ctrl+T".into(),
            show_in_files: "Ctrl+Shift+F".into(),
            delete_item: "Ctrl+Del".into(),
            pin_item: "Ctrl+Shift+P".into(),
            close_window: "Ctrl+W".into(),
            quit_app: "Ctrl+Q".into(),
        }
    }
}

impl Keybinds {
    pub fn shortcut_for_action(&self, action_id: &str) -> Option<&str> {
        match action_id {
            "toggle_favorite" => Some(self.toggle_favorite.as_str()),
            "assign_hotkey" => Some(self.assign_hotkey.as_str()),
            "run_admin" => Some(self.run_admin.as_str()),
            "reveal" => Some(self.reveal_in_explorer.as_str()),
            "copy_path" => Some(self.copy_path.as_str()),
            "open_terminal" => Some(self.open_in_terminal.as_str()),
            "show_in_files" => Some(self.show_in_files.as_str()),
            "delete" => Some(self.delete_item.as_str()),
            "pin" => Some(self.pin_item.as_str()),
            "close" => Some(self.close_window.as_str()),
            "quit_app" => Some(self.quit_app.as_str()),
            _ => None,
        }
    }

    pub fn set_by_id(&mut self, id: &str, raw_chord: &str) -> bool {
        let Some(formatted) = format_keybind_display(raw_chord) else {
            return false;
        };
        let slot = match id {
            "toggle_actions" => &mut self.toggle_actions,
            "open_settings" => &mut self.open_settings,
            "cycle_file_filter" => &mut self.cycle_file_filter,
            "toggle_favorite" => &mut self.toggle_favorite,
            "assign_hotkey" => &mut self.assign_hotkey,
            "run_admin" => &mut self.run_admin,
            "reveal_in_explorer" => &mut self.reveal_in_explorer,
            "copy_path" => &mut self.copy_path,
            "open_in_terminal" => &mut self.open_in_terminal,
            "show_in_files" => &mut self.show_in_files,
            "delete_item" => &mut self.delete_item,
            "pin_item" => &mut self.pin_item,
            "close_window" => &mut self.close_window,
            "quit_app" => &mut self.quit_app,
            _ => return false,
        };
        *slot = formatted;
        true
    }

    pub fn reset_by_id(&mut self, id: &str) -> bool {
        let defaults = Self::default();
        match id {
            "all" => *self = defaults,
            "toggle_actions" => self.toggle_actions = defaults.toggle_actions,
            "open_settings" => self.open_settings = defaults.open_settings,
            "cycle_file_filter" => self.cycle_file_filter = defaults.cycle_file_filter,
            "toggle_favorite" => self.toggle_favorite = defaults.toggle_favorite,
            "assign_hotkey" => self.assign_hotkey = defaults.assign_hotkey,
            "run_admin" => self.run_admin = defaults.run_admin,
            "reveal_in_explorer" => self.reveal_in_explorer = defaults.reveal_in_explorer,
            "copy_path" => self.copy_path = defaults.copy_path,
            "open_in_terminal" => self.open_in_terminal = defaults.open_in_terminal,
            "show_in_files" => self.show_in_files = defaults.show_in_files,
            "delete_item" => self.delete_item = defaults.delete_item,
            "pin_item" => self.pin_item = defaults.pin_item,
            "close_window" => self.close_window = defaults.close_window,
            "quit_app" => self.quit_app = defaults.quit_app,
            _ => return false,
        }
        true
    }

    fn normalize(&mut self) {
        let d = Self::default();
        let pairs: [(&mut String, String); 14] = [
            (&mut self.toggle_actions, d.toggle_actions),
            (&mut self.open_settings, d.open_settings),
            (&mut self.cycle_file_filter, d.cycle_file_filter),
            (&mut self.toggle_favorite, d.toggle_favorite),
            (&mut self.assign_hotkey, d.assign_hotkey),
            (&mut self.run_admin, d.run_admin),
            (&mut self.reveal_in_explorer, d.reveal_in_explorer),
            (&mut self.copy_path, d.copy_path),
            (&mut self.open_in_terminal, d.open_in_terminal),
            (&mut self.show_in_files, d.show_in_files),
            (&mut self.delete_item, d.delete_item),
            (&mut self.pin_item, d.pin_item),
            (&mut self.close_window, d.close_window),
            (&mut self.quit_app, d.quit_app),
        ];
        let mut used: Vec<String> = Vec::with_capacity(pairs.len());
        for i in 0..pairs.len() {
            let current = (*pairs[i].0).clone();
            let fallback = pairs[i].1.clone();
            let candidate = format_keybind_display(&current).unwrap_or_else(|| fallback.clone());
            let norm = normalize_keybind(&candidate);
            if !norm.is_empty() && !used.iter().any(|u| u == &norm) {
                *pairs[i].0 = candidate;
                used.push(norm);
                continue;
            }
            let fallback_clean = format_keybind_display(&fallback).unwrap_or_default();
            let fallback_norm = normalize_keybind(&fallback_clean);
            if !fallback_norm.is_empty() && !used.iter().any(|u| u == &fallback_norm) {
                *pairs[i].0 = fallback_clean;
                used.push(fallback_norm);
                continue;
            }
            if !fallback_norm.is_empty()
                && let Some(owner) = used.iter().position(|u| u == &fallback_norm)
            {
                let owner_fallback = format_keybind_display(&pairs[owner].1).unwrap_or_default();
                let owner_fallback_norm = normalize_keybind(&owner_fallback);
                let owner_fallback_free = !owner_fallback_norm.is_empty()
                    && !used
                        .iter()
                        .enumerate()
                        .any(|(idx, u)| idx != owner && u == &owner_fallback_norm);
                if owner_fallback_free {
                    *pairs[owner].0 = owner_fallback;
                    used[owner] = owner_fallback_norm;
                    *pairs[i].0 = fallback_clean;
                    used.push(fallback_norm);
                    continue;
                }
            }
            *pairs[i].0 = String::new();
        }
    }

    fn from_json_value(value: &serde_json::Value, base: &Self) -> Self {
        let mut keybinds = base.clone();
        let Some(map) = value.as_object() else {
            return keybinds;
        };
        macro_rules! field {
            ($name:ident) => {
                if let Some(raw) = map.get(stringify!($name))
                    && let Ok(parsed) = serde_json::from_value::<String>(raw.clone())
                {
                    keybinds.$name = parsed;
                }
            };
        }
        field!(toggle_actions);
        field!(open_settings);
        field!(cycle_file_filter);
        field!(toggle_favorite);
        field!(assign_hotkey);
        field!(run_admin);
        field!(reveal_in_explorer);
        field!(copy_path);
        field!(open_in_terminal);
        field!(show_in_files);
        field!(delete_item);
        field!(pin_item);
        field!(close_window);
        field!(quit_app);
        keybinds
    }
}

pub fn normalize_keybind(chord: &str) -> String {
    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;
    let mut has_meta = false;
    let mut key: Option<String> = None;

    for raw in chord.split('+') {
        let tok = raw.trim().to_ascii_lowercase();
        if tok.is_empty() {
            continue;
        }
        match tok.as_str() {
            "ctrl" | "control" => has_ctrl = true,
            "alt" | "option" => has_alt = true,
            "shift" => has_shift = true,
            "win" | "meta" | "super" => has_meta = true,
            _ => {
                if key.is_some() {
                    return String::new();
                }
                key = Some(match tok.as_str() {
                    "enter" | "return" => "return".into(),
                    "del" | "delete" => "delete".into(),
                    "space" | "spc" => "space".into(),
                    "bksp" | "backspace" => "backspace".into(),
                    "comma" => ",".into(),
                    "period" => ".".into(),
                    other => other.to_string(),
                });
            }
        }
    }
    let Some(k) = key else { return String::new() };
    let mut parts = Vec::with_capacity(5);
    if has_ctrl {
        parts.push("ctrl");
    }
    if has_alt {
        parts.push("alt");
    }
    if has_shift {
        parts.push("shift");
    }
    if has_meta {
        parts.push("meta");
    }
    let mut out = parts.join("+");
    if !out.is_empty() {
        out.push('+');
    }
    out.push_str(&k);
    out
}

pub fn format_keybind_display(chord: &str) -> Option<String> {
    let norm = normalize_keybind(chord);
    if norm.is_empty() {
        return None;
    }
    let parts: Vec<&str> = norm.split('+').collect();
    let key = *parts.last()?;
    let mods = &parts[..parts.len() - 1];
    let is_fn_key =
        key.starts_with('f') && key[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n));
    let is_standalone_key =
        is_fn_key || matches!(key, "tab" | "delete" | "insert" | "home" | "end");
    let has_non_shift_mod = mods.iter().any(|m| matches!(*m, "ctrl" | "alt" | "meta"));
    let has_shift = mods.contains(&"shift");
    let is_shift_enter = has_shift && key == "return";
    if !is_standalone_key && !has_non_shift_mod && !is_shift_enter {
        return None;
    }

    let mut pretty = Vec::with_capacity(parts.len());
    for m in mods {
        pretty.push(match *m {
            "ctrl" => "Ctrl".to_string(),
            "alt" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            "meta" => "Win".to_string(),
            other => other.to_string(),
        });
    }
    let key_disp = match key {
        "return" => "Enter".to_string(),
        "delete" => "Del".to_string(),
        "space" => "Space".to_string(),
        "backspace" => "Backspace".to_string(),
        "tab" => "Tab".to_string(),
        "insert" => "Insert".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        s if is_fn_key => s.to_ascii_uppercase(),
        s if s.len() == 1 => s.to_ascii_uppercase(),
        other => other.to_string(),
    };
    pretty.push(key_disp);
    Some(pretty.join("+"))
}

fn default_true() -> bool {
    true
}

fn default_clipboard_retention_days() -> u32 {
    30
}

fn default_clipboard_max_image_mb() -> u32 {
    250
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    // General
    pub hotkey_label: String,
    pub hotkey_modifiers: u32,
    pub hotkey_vk: u32,
    pub launch_at_startup: bool,
    pub monitor_preference: MonitorPreference,
    pub reset_on_hide: bool,
    pub clipboard_enabled: bool,
    pub clipboard_max_items: usize,
    #[serde(default)]
    pub clipboard_excluded_apps: Vec<String>,
    #[serde(default = "default_true")]
    pub clipboard_bump_on_paste: bool,
    #[serde(default = "default_clipboard_retention_days")]
    pub clipboard_retention_days: u32,
    #[serde(default = "default_clipboard_max_image_mb")]
    pub clipboard_max_image_mb: u32,

    // Appearance
    pub theme_mode: ThemeMode,
    pub window_size: WindowSizePreset,
    pub surface_opacity: SurfaceOpacity,
    pub accent_preset: u8,
    pub compact_density: bool,
    pub simple_mode: bool,
    pub show_root_preview: bool,
    pub show_favorites_dock: bool,
    pub show_quick_ai_hint: bool,

    // Search & Files
    pub root_include_files: bool,
    pub root_max_files: usize,
    pub enable_live_currency_rates: bool,
    pub disabled_providers: Vec<String>,
    pub indexed_roots: Vec<String>,
    pub excluded_dirs: Vec<String>,

    // AI
    pub ai_backend: String,
    pub ai_model: String,
    pub ai_base_url: String,
    pub ai_system_prompt: String,

    // Customizable keyboard shortcuts
    pub keybinds: Keybinds,

    // Raycast-style pinned Favorites (ordered item IDs) & custom command/app Aliases (item_id -> alias)
    pub favorites: Vec<String>,
    pub aliases: HashMap<String, String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            hotkey_label: "Alt+Space".into(),
            hotkey_modifiers: (MOD_ALT | MOD_NOREPEAT).0,
            hotkey_vk: u32::from(VK_SPACE.0),
            launch_at_startup: false,
            monitor_preference: MonitorPreference::FocusedWindow,
            reset_on_hide: true,
            clipboard_enabled: true,
            clipboard_max_items: 200,
            clipboard_excluded_apps: Vec::new(),
            clipboard_bump_on_paste: true,
            clipboard_retention_days: default_clipboard_retention_days(),
            clipboard_max_image_mb: default_clipboard_max_image_mb(),

            theme_mode: ThemeMode::System,
            window_size: WindowSizePreset::Default,
            surface_opacity: SurfaceOpacity::Balanced,
            accent_preset: 0,
            compact_density: false,
            simple_mode: false,
            show_root_preview: true,
            show_favorites_dock: true,
            show_quick_ai_hint: true,

            root_include_files: true,
            root_max_files: 5,
            enable_live_currency_rates: true,
            disabled_providers: Vec::new(),
            indexed_roots: Vec::new(),
            excluded_dirs: Vec::new(),

            ai_backend: "ollama".into(),
            ai_model: "llama3.2".into(),
            ai_base_url: "http://localhost:11434".into(),
            ai_system_prompt: "Be concise and helpful.".into(),
            keybinds: Keybinds::default(),
            favorites: Vec::new(),
            aliases: HashMap::new(),
        }
    }
}

impl AppSettings {
    pub fn load(storage: &Storage) -> Self {
        let value = storage
            .get_setting(SETTINGS_KEY)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
        let mut settings = value
            .as_ref()
            .map(Self::from_json_value)
            .unwrap_or_default();
        let has_json_currency = value
            .as_ref()
            .and_then(|v| v.get("enable_live_currency_rates"))
            .and_then(|v| v.as_bool())
            .is_some();
        if !has_json_currency
            && let Some(legacy) = storage.get_setting(LEGACY_LIVE_CURRENCY_KEY).ok().flatten()
        {
            settings.enable_live_currency_rates = legacy.eq_ignore_ascii_case("true");
        }
        settings.normalize();
        settings
    }

    pub fn save(&self, storage: &Storage) -> Result<()> {
        self.save_normalized(storage)?;
        Ok(())
    }

    pub fn save_normalized(&self, storage: &Storage) -> Result<Self> {
        let mut normalized = self.clone();
        normalized.normalize();
        let json = serde_json::to_string(&normalized)?;
        let legacy = if normalized.enable_live_currency_rates {
            "true"
        } else {
            "false"
        };
        let existing_json = storage.get_setting(SETTINGS_KEY)?;
        let existing_legacy = storage.get_setting(LEGACY_LIVE_CURRENCY_KEY)?;
        if existing_json.as_deref() != Some(json.as_str())
            || existing_legacy.as_deref() != Some(legacy)
        {
            storage.set_settings(&[
                (SETTINGS_KEY, json.as_str()),
                (LEGACY_LIVE_CURRENCY_KEY, legacy),
            ])?;
        }
        Ok(normalized)
    }

    fn from_json_value(value: &serde_json::Value) -> Self {
        let mut settings = Self::default();
        let Some(map) = value.as_object() else {
            return settings;
        };
        macro_rules! field {
            ($name:ident) => {
                if let Some(raw) = map.get(stringify!($name))
                    && let Ok(parsed) = serde_json::from_value(raw.clone())
                {
                    settings.$name = parsed;
                }
            };
        }
        field!(hotkey_label);
        field!(hotkey_modifiers);
        field!(hotkey_vk);
        field!(launch_at_startup);
        field!(monitor_preference);
        field!(reset_on_hide);
        field!(clipboard_enabled);
        field!(clipboard_max_items);
        field!(clipboard_excluded_apps);
        field!(clipboard_bump_on_paste);
        field!(clipboard_retention_days);
        field!(clipboard_max_image_mb);
        field!(theme_mode);
        field!(window_size);
        field!(surface_opacity);
        field!(accent_preset);
        field!(compact_density);
        field!(simple_mode);
        field!(show_root_preview);
        field!(show_favorites_dock);
        field!(show_quick_ai_hint);
        field!(root_include_files);
        field!(root_max_files);
        field!(enable_live_currency_rates);
        field!(disabled_providers);
        field!(indexed_roots);
        field!(excluded_dirs);
        field!(ai_backend);
        field!(ai_model);
        field!(ai_base_url);
        field!(ai_system_prompt);
        if let Some(raw) = map.get("keybinds") {
            settings.keybinds = Keybinds::from_json_value(raw, &settings.keybinds);
        }
        field!(favorites);
        field!(aliases);
        settings
    }

    /// Returns `(logical_width, logical_height, anchor_logical_height)` for the current UI state.
    ///
    /// In Simple Mode, Root Search stays anchored to the top edge of the full preset height so
    /// expanding downward from the collapsed search bar never shifts the search bar vertically.
    pub fn target_geometry(
        &self,
        is_root: bool,
        query_empty: bool,
        settings_open: bool,
        ai_panel_active: bool,
    ) -> (i32, i32, i32) {
        let (full_w, full_h) = self.window_size.dimensions();
        if !self.simple_mode || settings_open || ai_panel_active || !is_root {
            return (full_w, full_h, full_h);
        }
        let (simple_w, simple_h) = self.window_size.simple_dimensions();
        if query_empty {
            (simple_w, SIMPLE_COLLAPSED_HEIGHT, full_h)
        } else {
            (simple_w, simple_h, full_h)
        }
    }

    pub fn apply_hotkey_preset(&mut self, label: &str) -> bool {
        let Some((modifiers, vk, display)) = parse_global_hotkey(label) else {
            return false;
        };
        self.hotkey_label = display;
        self.hotkey_modifiers = modifiers;
        self.hotkey_vk = vk;
        true
    }

    pub fn is_favorite(&self, item_id: &str) -> bool {
        self.favorites.iter().any(|id| id == item_id)
    }

    pub fn toggle_favorite(&mut self, item_id: &str) -> bool {
        if let Some(pos) = self.favorites.iter().position(|id| id == item_id) {
            self.favorites.remove(pos);
            false
        } else {
            self.favorites.push(item_id.to_string());
            true
        }
    }

    /// Reorder the visible Favorites Dock by moving `from_idx` to `to_idx`.
    /// Preserves any favorites beyond the visible dock slots and only promotes
    /// starter items when needed to keep the moved item at `to_idx`.
    pub fn reorder_dock_favorites(
        &mut self,
        visible_dock_ids: &[String],
        from_idx: usize,
        to_idx: usize,
    ) -> bool {
        if visible_dock_ids.is_empty()
            || from_idx >= visible_dock_ids.len()
            || to_idx >= visible_dock_ids.len()
            || from_idx == to_idx
        {
            return false;
        }

        let mut reordered = visible_dock_ids.to_vec();
        let moved = reordered.remove(from_idx);
        reordered.insert(to_idx, moved);

        let existing_set: std::collections::HashSet<&str> =
            self.favorites.iter().map(String::as_str).collect();
        let last_needed = reordered
            .iter()
            .enumerate()
            .rev()
            .find(|(idx, id)| *idx == to_idx || existing_set.contains(id.as_str()))
            .map(|(idx, _)| idx)
            .unwrap_or(to_idx);

        let mut next: Vec<String> = reordered.into_iter().take(last_needed + 1).collect();
        let mut seen: std::collections::HashSet<String> = next.iter().cloned().collect();
        for fav in &self.favorites {
            if seen.insert(fav.clone()) {
                next.push(fav.clone());
            }
        }

        if next == self.favorites {
            return false;
        }
        self.favorites = next;
        true
    }

    pub fn set_alias(&mut self, item_id: &str, alias: &str) {
        let clean = alias.trim().to_lowercase();
        if clean.is_empty() {
            self.aliases.remove(item_id);
        } else {
            self.aliases.insert(item_id.to_string(), clean);
        }
    }

    pub fn remove_alias(&mut self, item_id: &str) {
        self.aliases.remove(item_id);
    }

    pub fn is_clipboard_app_excluded(&self, source_app: Option<&str>) -> bool {
        let Some(raw_src) = source_app else {
            return false;
        };
        let src = normalize_process_name(raw_src);
        if src.is_empty() {
            return false;
        }
        self.clipboard_excluded_apps.iter().any(|entry| {
            let norm = normalize_process_name(entry);
            !norm.is_empty() && norm == src
        })
    }

    fn normalize(&mut self) {
        self.clipboard_max_items = self.clipboard_max_items.clamp(10, 5_000);
        self.clipboard_retention_days = self.clipboard_retention_days.min(3_650);
        self.clipboard_max_image_mb = self.clipboard_max_image_mb.min(4_096);
        self.clipboard_excluded_apps = self
            .clipboard_excluded_apps
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.root_max_files = self.root_max_files.clamp(1, 25);
        if self.accent_preset > 5 {
            self.accent_preset = 0;
        }
        if self.hotkey_vk == 0 || self.hotkey_modifiers == 0 {
            if let Some((mods, vk, display)) = parse_global_hotkey(&self.hotkey_label) {
                self.hotkey_label = display;
                self.hotkey_modifiers = mods;
                self.hotkey_vk = vk;
            } else {
                self.hotkey_label = "Alt+Space".into();
                self.hotkey_modifiers = (MOD_ALT | MOD_NOREPEAT).0;
                self.hotkey_vk = u32::from(VK_SPACE.0);
            }
        } else {
            self.hotkey_modifiers |= MOD_NOREPEAT.0;
        }
        self.keybinds.normalize();
        let mut seen = std::collections::HashSet::new();
        self.favorites
            .retain(|id| !id.trim().is_empty() && seen.insert(id.clone()));
        self.aliases
            .retain(|k, v| !k.trim().is_empty() && !v.trim().is_empty());
    }
}

fn normalize_process_name(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

pub fn parse_global_hotkey(label: &str) -> Option<(u32, u32, String)> {
    let (mods, vk) = parse_hotkey_preset(label)?;
    let display = format_keybind_display(label).unwrap_or_else(|| label.trim().to_string());
    Some((mods, vk, display))
}

pub fn parse_hotkey_preset(label: &str) -> Option<(u32, u32)> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut modifiers: u32 = 0;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            return None;
        }
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "alt" => modifiers |= MOD_ALT.0,
            "ctrl" | "control" => modifiers |= MOD_CONTROL.0,
            "shift" => modifiers |= MOD_SHIFT.0,
            "win" | "super" | "meta" => modifiers |= MOD_WIN.0,
            _ => {
                if vk.is_some() {
                    return None;
                }
                vk = parse_vk_token(&lower);
                vk?;
            }
        }
    }

    let key = vk?;
    let is_function_key = (0x70..=0x87).contains(&key);
    if modifiers == 0 && !is_function_key {
        return None;
    }
    Some((modifiers | MOD_NOREPEAT.0, key))
}

fn parse_vk_token(lower: &str) -> Option<u32> {
    match lower {
        "space" | "spacebar" => Some(u32::from(VK_SPACE.0)),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "backspace" | "bksp" => Some(0x08),
        "esc" | "escape" => Some(0x1B),
        "left" => Some(0x25),
        "up" => Some(0x26),
        "right" => Some(0x27),
        "down" => Some(0x28),
        "insert" => Some(0x2D),
        "del" | "delete" => Some(0x2E),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "`" | "grave" | "tilde" | "backtick" => Some(0xC0),
        "-" | "minus" => Some(0xBD),
        "=" | "equal" => Some(0xBB),
        "[" => Some(0xDB),
        "]" => Some(0xDD),
        "\\" => Some(0xDC),
        "'" => Some(0xDE),
        "/" | "slash" => Some(0xBF),
        ";" | "semicolon" => Some(0xBA),
        "," | "comma" => Some(0xBC),
        "." | "period" => Some(0xBE),
        _ => {
            if let Some(num_str) = lower.strip_prefix('f')
                && let Ok(n) = num_str.parse::<u32>()
                && (1..=24).contains(&n)
            {
                return Some(0x6F + n);
            }
            let bytes = lower.as_bytes();
            if bytes.len() == 1 {
                let b = bytes[0];
                if b.is_ascii_alphabetic() {
                    return Some(u32::from(b.to_ascii_uppercase()));
                }
                if b.is_ascii_digit() {
                    return Some(u32::from(b));
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let display = format_keybind_display(chord).unwrap_or_else(|| {
                panic!("default keybind {name}={chord:?} failed display format")
            });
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
}
