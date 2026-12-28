use anyhow::Result;

use crate::core::storage::Storage;

use super::{AppSettings, Keybinds};

pub const SETTINGS_KEY: &str = "app_settings_v1";
pub const LEGACY_LIVE_CURRENCY_KEY: &str = "enable_live_currency_rates";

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
        field!(run_as_admin);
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
        field!(plugins_enabled);
        field!(plugins);
        settings
    }
}
