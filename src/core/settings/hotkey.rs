use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_SPACE,
};

use super::{AppSettings, format_keybind_display};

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

impl AppSettings {
    pub fn apply_hotkey_preset(&mut self, label: &str) -> bool {
        let Some((modifiers, vk, display)) = parse_global_hotkey(label) else {
            return false;
        };
        self.hotkey_label = display;
        self.hotkey_modifiers = modifiers;
        self.hotkey_vk = vk;
        true
    }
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
