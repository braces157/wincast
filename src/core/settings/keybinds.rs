use serde::{Deserialize, Serialize};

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

    pub(super) fn normalize(&mut self) {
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

    pub(super) fn from_json_value(value: &serde_json::Value, base: &Self) -> Self {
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
