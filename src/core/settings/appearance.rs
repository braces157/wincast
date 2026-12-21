use serde::{Deserialize, Serialize};

use crate::platform::window_host::{BackdropMode, LauncherSize, MonitorTarget};

use super::AppSettings;

pub const SIMPLE_COLLAPSED_HEIGHT: i32 = 56;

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

impl AppSettings {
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
}
