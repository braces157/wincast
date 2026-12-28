mod appearance;
mod hotkey;
mod keybinds;
mod persistence;
#[cfg(test)]
mod tests;

pub use appearance::{
    MonitorPreference, SIMPLE_COLLAPSED_HEIGHT, SurfaceOpacity, ThemeMode, WindowSizePreset,
};
pub use hotkey::{HOTKEY_PRESETS, parse_global_hotkey, parse_hotkey_preset};
pub use keybinds::{Keybinds, format_keybind_display, normalize_keybind};
pub use persistence::{LEGACY_LIVE_CURRENCY_KEY, SETTINGS_KEY};

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_NOREPEAT, VK_SPACE};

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
    pub hotkey_label: String,
    pub hotkey_modifiers: u32,
    pub hotkey_vk: u32,
    pub launch_at_startup: bool,
    pub run_as_admin: bool,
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

    pub theme_mode: ThemeMode,
    pub window_size: WindowSizePreset,
    pub surface_opacity: SurfaceOpacity,
    pub accent_preset: u8,
    pub compact_density: bool,
    pub simple_mode: bool,
    pub show_root_preview: bool,
    pub show_favorites_dock: bool,
    pub show_quick_ai_hint: bool,

    pub root_include_files: bool,
    pub root_max_files: usize,
    pub enable_live_currency_rates: bool,
    pub disabled_providers: Vec<String>,
    pub indexed_roots: Vec<String>,
    pub excluded_dirs: Vec<String>,

    pub ai_backend: String,
    pub ai_model: String,
    pub ai_base_url: String,
    pub ai_system_prompt: String,

    pub keybinds: Keybinds,

    pub favorites: Vec<String>,
    pub aliases: HashMap<String, String>,

    /// Switches every plugin off at once without forgetting the individual choices.
    pub plugins_enabled: bool,
    /// Only the plugins the user switched; the rest follow their built-in default.
    pub plugins: BTreeMap<String, bool>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            hotkey_label: "Alt+Space".into(),
            hotkey_modifiers: (MOD_ALT | MOD_NOREPEAT).0,
            hotkey_vk: u32::from(VK_SPACE.0),
            launch_at_startup: false,
            run_as_admin: false,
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
            plugins_enabled: true,
            plugins: BTreeMap::new(),
        }
    }
}

impl AppSettings {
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
