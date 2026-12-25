mod classify;
mod dock;
mod format;
mod providers;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use crate::app_state::SharedRuntime;
use crate::core::settings::AppSettings;
use crate::core::types::{IconSource, PreviewContent, PreviewMetaRow, ResultItem};
use crate::platform::icons::RgbaIcon;
use crate::providers::utilities::{parse_color, rgb_to_hsl};

pub use classify::{classify_clipboard_entry, looks_like_code, looks_like_url};
pub use dock::{DockCandidate, build_favorites_dock, truncate_dock_title};
use format::format_count_compact;
pub use format::{
    format_number_commas, format_relative_age, format_value_with_commas, parse_ai_markdown_blocks,
};
use providers::{
    build_app_inspector, build_calculator_inspector, build_clipboard_inspector,
    build_file_inspector, build_process_inspector, build_smart_paste_inspector,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChipAction {
    Action(&'static str),
    Query(&'static str),
    Ai(&'static str),
    Snap(&'static str),
    Copy(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewChip {
    pub label: String,
    pub action: ChipAction,
}

impl PreviewChip {
    fn new(label: impl Into<String>, action: ChipAction) -> Self {
        Self {
            label: label.into(),
            action,
        }
    }

    fn action(label: impl Into<String>, id: &'static str) -> Self {
        Self::new(label, ChipAction::Action(id))
    }
}

#[derive(Debug, Clone, Default)]
pub struct InspectorSnapshot {
    pub title: String,
    pub subtitle: String,
    pub eyebrow: String,
    pub big_value: String,
    pub text: String,
    pub is_code: bool,
    pub is_hero_text: bool,
    pub image_path: Option<PathBuf>,
    pub image: Option<Arc<RgbaIcon>>,
    pub icon_key: String,
    pub icon_source: IconSource,
    pub swatch_rgb: Option<(u8, u8, u8)>,
    pub stats: Vec<(String, String)>,
    pub chips_title: String,
    pub chips: Vec<PreviewChip>,
    pub meta: Vec<PreviewMetaRow>,
    pub loading: bool,
    pub copyable: bool,
}

pub fn build_inspector_for_item(
    rt: &SharedRuntime,
    item: &ResultItem,
    settings: &AppSettings,
) -> InspectorSnapshot {
    match item.provider_id {
        "calculator" => build_calculator_inspector(&rt.storage, item),
        "clipboard" => build_clipboard_inspector(item),
        "files" => {
            build_file_inspector(item, || rt.engine.build_preview(item.provider_id, &item.id))
        }
        "apps" => build_app_inspector(
            &rt.storage,
            rt.apps.find_entry_by_id(&item.id),
            item,
            settings,
        ),
        "system_commands" => build_command_inspector(rt, item, settings),
        "utilities" => build_utility_inspector(item),
        "quicklinks" => build_quicklink_snippet_inspector(item),
        "windows_open" => build_open_window_inspector(item),
        "window_commands" => build_window_command_inspector(item),
        "kill_process" => build_process_inspector(item),
        "smart_paste" => build_smart_paste_inspector(item),
        "ai_chat" => build_ai_command_inspector(rt, item),
        crate::plugins::PROVIDER_ID => build_plugin_inspector(item),
        _ => build_generic_inspector(item),
    }
}

fn build_command_inspector(
    rt: &SharedRuntime,
    item: &ResultItem,
    settings: &AppSettings,
) -> InspectorSnapshot {
    let icon_key = match &item.icon {
        IconSource::Symbol(s) => s.clone(),
        _ => "script".into(),
    };
    let default_subtitle = match item.id.as_str() {
        "mode:files" => "Local file search · Prefix f".to_string(),
        "mode:clipboard" => "Clipboard history & swatches".to_string(),
        "mode:window_mgr" => "Snap & arrange active windows".to_string(),
        "mode:kill_process" => "Terminate running processes · Prefix kill".to_string(),
        "mode:plugins" => format!("{} small built-in tools", crate::plugins::PLUGINS.len()),
        "sys:settings" => "Preferences, hotkeys & themes".to_string(),
        _ => settings
            .aliases
            .get(&item.id)
            .map(|al| format!("Built-in · Alias {al}"))
            .unwrap_or_else(|| "Built-in Wincast tool".to_string()),
    };
    let mut snap = InspectorSnapshot {
        title: item.title.clone(),
        subtitle: default_subtitle,
        eyebrow: item.badge.clone(),
        text: item.subtitle.clone(),
        icon_source: item.icon.clone(),
        icon_key,
        ..Default::default()
    };

    match item.id.as_str() {
        "mode:files" => {
            let st = rt.file_index.status_summary();
            snap.stats = vec![(
                format_count_compact(st.file_count),
                if st.is_indexing {
                    "Files indexed so far".into()
                } else {
                    "Files indexed".into()
                },
            )];
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Open Search Files", "run"));
            snap.chips.push(PreviewChip::new(
                "Search with f <query>",
                ChipAction::Query("f "),
            ));
        }
        "mode:clipboard" => {
            let ((total, pinned), latest) = {
                let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
                (
                    storage.clipboard_counts().unwrap_or_default(),
                    storage.list_clipboard_summaries(3).unwrap_or_default(),
                )
            };
            snap.stats = vec![
                (total.to_string(), "Saved".into()),
                (pinned.to_string(), "Pinned".into()),
                (settings.clipboard_max_items.to_string(), "Limit".into()),
            ];
            for (i, c) in latest.into_iter().enumerate() {
                snap.meta.push(PreviewMetaRow::new(
                    format!("Recent {}", i + 1),
                    c.preview_text,
                ));
            }
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Open Clipboard History", "run"));
        }
        "mode:ai_chat" => {
            snap.subtitle = ai_model_label(rt);
            snap.chips_title = "Try asking".into();
            snap.chips.push(PreviewChip::new(
                "Summarize my clipboard",
                ChipAction::Ai("Summarize my clipboard concisely in bullet points."),
            ));
            snap.chips.push(PreviewChip::new(
                "Find what uses port 3000 on Windows",
                ChipAction::Ai(
                    "What PowerShell command shows what process uses port 3000 on Windows?",
                ),
            ));
            snap.chips.push(PreviewChip::new(
                "Write a crisp git commit message",
                ChipAction::Ai("Write a crisp conventional git commit message template."),
            ));
        }
        "mode:quicklinks" => {
            let links = rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .list_quicklinks();
            if let Ok(links) = links {
                snap.subtitle = format!("{} quicklinks saved", links.len());
                for ql in links.into_iter().take(4) {
                    snap.meta.push(PreviewMetaRow::new(ql.keyword, ql.name));
                }
            }
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Browse Quicklinks", "run"));
        }
        "mode:snippets" => {
            let snips = rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .list_snippets();
            if let Ok(snips) = snips {
                snap.subtitle = format!("{} snippets saved", snips.len());
                for sn in snips.into_iter().take(4) {
                    snap.meta.push(PreviewMetaRow::new(sn.keyword, sn.name));
                }
            }
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Browse Snippets", "run"));
        }
        "mode:window_mgr" => {
            snap.chips_title = "Instant layouts & desktops".into();
            snap.chips.push(PreviewChip::new(
                "Left Half",
                ChipAction::Snap("wm:left_half"),
            ));
            snap.chips.push(PreviewChip::new(
                "Right Half",
                ChipAction::Snap("wm:right_half"),
            ));
            snap.chips.push(PreviewChip::new(
                "Center (70%)",
                ChipAction::Snap("wm:center_70"),
            ));
            snap.chips.push(PreviewChip::new(
                "Maximize",
                ChipAction::Snap("wm:maximize"),
            ));
            snap.chips.push(PreviewChip::new(
                "Prev Desktop",
                ChipAction::Snap("wm:prev_desktop"),
            ));
            snap.chips.push(PreviewChip::new(
                "Next Desktop",
                ChipAction::Snap("wm:next_desktop"),
            ));
        }
        "mode:plugins" => {
            let on = crate::plugins::enabled_set(settings).len();
            snap.meta
                .push(PreviewMetaRow::new("Turned on", on.to_string()));
            snap.meta.push(PreviewMetaRow::new("Try", "emoji fire"));
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Browse Plugins", "run"));
        }
        "mode:kill_process" => {
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Open Running Processes", "run"));
            snap.chips.push(PreviewChip::new(
                "Search with kill <name>",
                ChipAction::Query("kill "),
            ));
        }
        "sys:settings" => {
            snap.meta.push(PreviewMetaRow::new(
                "Shortcut",
                settings.keybinds.open_settings.clone(),
            ));
            snap.meta
                .push(PreviewMetaRow::new("Hotkey", settings.hotkey_label.clone()));
            snap.chips_title = "Open".into();
            snap.chips.push(PreviewChip::action("Open Settings", "run"));
        }
        _ => {
            if let Some(al) = settings.aliases.get(&item.id) {
                snap.meta.push(PreviewMetaRow::new("Alias", al.clone()));
            }
        }
    }

    snap
}

fn build_utility_inspector(item: &ResultItem) -> InspectorSnapshot {
    if item.badge == "Color"
        && let Some((r, g, b)) = parse_color(&item.title)
    {
        let hex = format!("#{r:02X}{g:02X}{b:02X}");
        let (h, s, l) = rgb_to_hsl(r, g, b);
        return InspectorSnapshot {
            title: hex.clone(),
            eyebrow: "Color".into(),
            swatch_rgb: Some((r, g, b)),
            text: hex.clone(),
            copyable: true,
            meta: vec![
                PreviewMetaRow::new("HEX", hex),
                PreviewMetaRow::new("RGB", format!("rgb({r}, {g}, {b})")),
                PreviewMetaRow::new("HSL", format!("hsl({h}, {s}%, {l}%)")),
            ],
            chips_title: "Copy".into(),
            chips: vec![
                PreviewChip::action("Copy HEX", "copy"),
                PreviewChip::action("Paste Value", "paste"),
            ],
            ..Default::default()
        };
    }

    build_generic_inspector(item)
}

fn build_plugin_inspector(item: &ResultItem) -> InspectorSnapshot {
    const MAX_HERO_CHARS: usize = 160;
    if item.badge == "Color" {
        return build_utility_inspector(item);
    }
    let mut snap = InspectorSnapshot {
        subtitle: item.badge.clone(),
        text: String::new(),
        ..build_generic_inspector(item)
    };
    let text = match &item.preview {
        PreviewContent::Rich {
            text,
            is_code,
            meta,
            ..
        } => {
            snap.is_code = *is_code;
            snap.meta = meta.clone();
            text
        }
        PreviewContent::Pixels { image, text, meta } => {
            snap.image = Some(Arc::clone(image));
            snap.meta = meta.clone();
            text
        }
        _ => &item.subtitle,
    };
    snap.text = text.clone();
    let is_answer = item
        .actions
        .first()
        .is_some_and(|a| matches!(a.id.as_str(), "copy" | "copy_secret"));
    snap.copyable = is_answer && !snap.text.is_empty();
    // Emoji and symbols are pasted, not copied, but are just as much the answer.
    let is_glyph = item.actions.first().is_some_and(|a| a.id == "use");
    snap.is_hero_text = (snap.copyable || is_glyph)
        && !snap.is_code
        && snap.image.is_none()
        && snap.text.chars().count() <= MAX_HERO_CHARS;
    snap
}

fn build_quicklink_snippet_inspector(item: &ResultItem) -> InspectorSnapshot {
    let is_snippet = item.badge == "Snippet";
    let body = match &item.preview {
        PreviewContent::Text(t) => t.clone(),
        _ => item.subtitle.clone(),
    };
    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: item.badge.clone(),
        eyebrow: if is_snippet {
            "Snippet".into()
        } else {
            "Quicklink".into()
        },
        text: body,
        is_code: is_snippet,
        copyable: true,
        icon_source: item.icon.clone(),
        icon_key: if is_snippet {
            "snippets".into()
        } else {
            "quicklinks".into()
        },
        ..Default::default()
    }
}

fn build_open_window_inspector(item: &ResultItem) -> InspectorSnapshot {
    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        eyebrow: "Open Window".into(),
        icon_source: item.icon.clone(),
        icon_key: "open_window".into(),
        chips_title: "Window actions".into(),
        chips: vec![
            PreviewChip::action("Focus Window", "focus"),
            PreviewChip::action("Close Window", "close"),
        ],
        ..Default::default()
    }
}

fn build_window_command_inspector(item: &ResultItem) -> InspectorSnapshot {
    let is_desktop = item.badge == "Desktop";
    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: if is_desktop {
            "Virtual Desktop".into()
        } else {
            "Window Layout".into()
        },
        eyebrow: if is_desktop {
            "Virtual Desktops".into()
        } else {
            "Window Management".into()
        },
        text: item.subtitle.clone(),
        icon_source: item.icon.clone(),
        icon_key: match &item.icon {
            IconSource::Symbol(s) => s.clone(),
            _ => "window".into(),
        },
        chips_title: if is_desktop {
            "Run".into()
        } else {
            "Apply".into()
        },
        chips: vec![PreviewChip::action(
            if is_desktop {
                item.title.clone()
            } else {
                format!("Snap: {}", item.title)
            },
            "snap",
        )],
        ..Default::default()
    }
}

fn ai_model_label(rt: &SharedRuntime) -> String {
    let (backend, model) = {
        let config = rt.ai_config.read().unwrap_or_else(|e| e.into_inner());
        (config.backend.as_str(), config.model.clone())
    };
    format!("{backend} · {model}")
}

fn build_ai_command_inspector(rt: &SharedRuntime, item: &ResultItem) -> InspectorSnapshot {
    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: ai_model_label(rt),
        eyebrow: "Wincast AI".into(),
        text: item.subtitle.clone(),
        icon_key: "ai".into(),
        chips_title: "Try asking".into(),
        chips: vec![
            PreviewChip::action("Run this command", "ask"),
            PreviewChip::new(
                "Port 3000 process on Windows?",
                ChipAction::Ai(
                    "What PowerShell command shows what process uses port 3000 on Windows?",
                ),
            ),
        ],
        ..Default::default()
    }
}

fn build_generic_inspector(item: &ResultItem) -> InspectorSnapshot {
    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: item.badge.clone(),
        eyebrow: item.badge.clone(),
        text: item.subtitle.clone(),
        icon_source: item.icon.clone(),
        icon_key: match &item.icon {
            IconSource::Symbol(s) => s.clone(),
            _ => "script".into(),
        },
        ..Default::default()
    }
}
