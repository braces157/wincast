use std::path::PathBuf;
use std::sync::Mutex;

use crate::app_state::SharedRuntime;
use crate::core::settings::AppSettings;
use crate::core::storage::{Storage, now_epoch_secs};
use crate::core::types::{
    ClipboardEntry, ClipboardFilter, IconSource, PreviewContent, PreviewMetaRow, ResultItem,
};
use crate::providers::apps::{AppEntry, AppLaunchTarget};
use crate::providers::utilities::{parse_color, rgb_to_hsl};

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

#[derive(Debug, Clone)]
pub struct DockCandidate {
    pub id: String,
    pub provider_id: &'static str,
    pub title: String,
    pub icon_source: IconSource,
    pub slot_hint: String,
}

impl DockCandidate {
    pub(crate) fn into_launch_target(self) -> (String, &'static str) {
        (self.id, self.provider_id)
    }
}

pub fn classify_clipboard_entry(entry: &ClipboardEntry) -> ClipboardFilter {
    if entry.kind == "image" {
        return ClipboardFilter::Images;
    }
    if entry.kind == "files" {
        return ClipboardFilter::Files;
    }
    let body = entry
        .text_content
        .as_deref()
        .unwrap_or(entry.preview_text.as_str())
        .trim();
    if parse_color(body).is_some() {
        return ClipboardFilter::Colors;
    }
    if looks_like_url(body) {
        return ClipboardFilter::Links;
    }
    ClipboardFilter::Text
}

pub fn looks_like_url(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    !lower.contains(char::is_whitespace)
        && (lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower.starts_with("www."))
}

pub fn looks_like_code(s: &str) -> bool {
    if s.lines().count() >= 3
        && (s.contains('{') || s.contains("->") || s.contains("fn ") || s.contains("import "))
    {
        return true;
    }
    let trimmed = s.trim();
    trimmed.starts_with("cargo ")
        || trimmed.starts_with("git ")
        || trimmed.starts_with("npm ")
        || trimmed.starts_with("python ")
        || trimmed.starts_with("Get-")
        || trimmed.starts_with("Set-")
        || trimmed.starts_with("SELECT ")
        || trimmed.starts_with("curl ")
}

pub fn format_relative_age(delta_secs: i64) -> String {
    let secs = delta_secs.max(0);
    if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else if secs < 86_400 * 30 {
        format!("{}d ago", secs / 86_400)
    } else {
        format!("{}mo ago", secs / (86_400 * 30))
    }
}

const MAX_DOCK_TITLE_CHARS: usize = 16;

pub fn truncate_dock_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.chars().count() <= MAX_DOCK_TITLE_CHARS {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(MAX_DOCK_TITLE_CHARS - 1).collect();
    let clean = prefix.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '(' | '[' | '-' | '–' | '—' | ':')
    });
    if clean.is_empty() {
        format!("{prefix}…")
    } else {
        format!("{clean}…")
    }
}

pub fn build_favorites_dock(rt: &SharedRuntime, settings: &AppSettings) -> Vec<DockCandidate> {
    dock_candidates(&settings.favorites, |id| rt.apps.find_entry_by_id(id))
}

fn dock_candidates(
    favorites: &[String],
    find_app: impl Fn(&str) -> Option<AppEntry>,
) -> Vec<DockCandidate> {
    const MAX_DOCK: usize = 5;
    let mut out: Vec<_> = favorites
        .iter()
        .filter_map(|id| resolve_dock_candidate(find_app(id), id))
        .take(MAX_DOCK)
        .collect();

    let starters = [
        "mode:ai_chat",
        "mode:files",
        "mode:clipboard",
        "mode:window_mgr",
        "sys:settings",
    ];
    for id in starters {
        if out.len() >= MAX_DOCK {
            break;
        }
        if out.iter().any(|c| c.id == id) {
            continue;
        }
        if let Some(candidate) = resolve_dock_candidate(find_app(id), id) {
            out.push(candidate);
        }
    }

    for (index, candidate) in out.iter_mut().enumerate() {
        candidate.title = truncate_dock_title(&candidate.title);
        candidate.slot_hint = format!("Alt {}", index + 1);
    }
    out
}

fn resolve_dock_candidate(app: Option<AppEntry>, id: &str) -> Option<DockCandidate> {
    if let Some(app) = app {
        let icon_source = match app.target {
            AppLaunchTarget::FilePath(p) => IconSource::ShellPath(p.to_string_lossy().into_owned()),
            AppLaunchTarget::AppsFolderAumid(a) => {
                IconSource::ShellPath(format!("shell:AppsFolder\\{a}"))
            }
        };
        return Some(DockCandidate {
            id: app.id,
            provider_id: "apps",
            title: app.name,
            icon_source,
            slot_hint: String::new(),
        });
    }

    let (title, symbol, provider_id): (&str, &str, &'static str) = match id {
        "mode:ai_chat" => ("Ask AI", "ai", "system_commands"),
        "mode:files" => ("Files", "files", "system_commands"),
        "mode:clipboard" => ("Clipboard", "clipboard", "system_commands"),
        "mode:window_mgr" => ("Layouts", "window", "system_commands"),
        "mode:kill_process" => ("Kill Process", "kill", "system_commands"),
        "mode:quicklinks" => ("Quicklinks", "quicklinks", "system_commands"),
        "mode:snippets" => ("Snippets", "snippets", "system_commands"),
        "sys:settings" => ("Settings", "settings", "system_commands"),
        "sys:lock" => ("Lock", "lock", "system_commands"),
        "sys:sleep" => ("Sleep", "sleep", "system_commands"),
        "sys:toggle_theme" => ("Theme", "theme", "system_commands"),
        "sys:task_manager" => ("Task Mgr", "window", "system_commands"),
        _ => return None,
    };

    Some(DockCandidate {
        id: id.to_string(),
        provider_id,
        title: title.to_string(),
        icon_source: IconSource::Symbol(symbol.into()),
        slot_hint: String::new(),
    })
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
        _ => build_generic_inspector(item),
    }
}

fn build_calculator_inspector(storage: &Mutex<Storage>, item: &ResultItem) -> InspectorSnapshot {
    let pretty_big = format_value_with_commas(&item.title);
    let mut snap = InspectorSnapshot {
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        eyebrow: "Calculator".into(),
        big_value: pretty_big,
        text: item.title.clone(),
        copyable: true,
        ..Default::default()
    };

    // Check currency result like "2541000 VND" or "125.00 USD"
    let parts: Vec<&str> = item.title.split_whitespace().collect();
    if parts.len() == 2
        && let Ok(val) = parts[0].replace(',', "").parse::<f64>()
        && parts[1].len() == 3
        && parts[1].bytes().all(|b| b.is_ascii_alphabetic())
    {
        let target_code = parts[1].to_ascii_uppercase();
        snap.eyebrow = "Currency".into();
        let rates = storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_currency_rates();
        if let Ok(rates) = rates
            && let Some(target_rate) = rates
                .iter()
                .find(|r| r.code.eq_ignore_ascii_case(&target_code))
                .map(|r| r.rate_per_usd)
                .or_else(|| (target_code == "USD").then_some(1.0))
            && target_rate > 0.0
        {
            let usd_amount = val / target_rate;
            for code in ["USD", "EUR", "GBP", "JPY", "VND"] {
                if code == target_code {
                    continue;
                }
                let rate = if code == "USD" {
                    Some(1.0)
                } else {
                    rates
                        .iter()
                        .find(|r| r.code.eq_ignore_ascii_case(code))
                        .map(|r| r.rate_per_usd)
                };
                if let Some(r) = rate {
                    let conv = usd_amount * r;
                    let raw_fmt = if matches!(code, "VND" | "JPY") {
                        format!("{:.0}", conv)
                    } else {
                        format!("{:.2}", conv)
                    };
                    snap.meta
                        .push(PreviewMetaRow::new(code, format_number_commas(&raw_fmt)));
                }
            }
            snap.meta
                .push(PreviewMetaRow::new("Source", "Cached FX rates"));
        }
    } else if let Ok(num) = item.title.replace(',', "").parse::<f64>()
        && num.is_finite()
    {
        if num >= 0.0 && num.fract() == 0.0 && num <= (u64::MAX as f64) {
            let u = num as u64;
            snap.meta
                .push(PreviewMetaRow::new("Hex", format!("0x{u:X}")));
            if u <= 0xFFFF_FFFF {
                snap.meta
                    .push(PreviewMetaRow::new("Binary", format!("{u:b}")));
            }
        }
        snap.meta
            .push(PreviewMetaRow::new("Scientific", format!("{num:.3e}")));
        let rounded = format!("{:.0}", num.round());
        snap.meta.push(PreviewMetaRow::new(
            "Rounded",
            format_number_commas(&rounded),
        ));
    }

    snap.chips_title = "Quick actions".into();
    snap.chips.push(PreviewChip::action("Copy Result", "copy"));
    snap.chips
        .push(PreviewChip::action("Paste Result", "paste"));
    snap
}

fn build_clipboard_inspector(item: &ResultItem) -> InspectorSnapshot {
    let mut snap = InspectorSnapshot {
        title: item.title.clone(),
        eyebrow: "Clipboard".into(),
        copyable: true,
        ..Default::default()
    };

    let pin_label = item
        .actions
        .iter()
        .find(|a| a.id == "pin")
        .map(|a| a.title.as_str())
        .unwrap_or(if item.badge == "Pinned" {
            "Unpin"
        } else {
            "Pin"
        });
    let is_files =
        matches!(&item.icon, IconSource::Symbol(s) if s == "files") || item.badge == "Files";

    match &item.preview {
        PreviewContent::ImagePath(p) => {
            snap.eyebrow = "Clipboard Image".into();
            if !p.as_os_str().is_empty() {
                snap.image_path = Some(p.clone());
                snap.meta.push(PreviewMetaRow::new("Type", "PNG Image"));
                snap.meta
                    .push(PreviewMetaRow::new("Captured", item.subtitle.clone()));
                snap.chips
                    .push(PreviewChip::action("Open Image", "open_image"));
            } else {
                snap.text = "Image file is no longer available on disk.".into();
                snap.meta
                    .push(PreviewMetaRow::new("Type", "PNG Image (Missing)"));
                snap.meta
                    .push(PreviewMetaRow::new("Captured", item.subtitle.clone()));
            }
        }
        PreviewContent::Text(full) => {
            let trimmed = full.trim();
            if is_files {
                let count = full.lines().filter(|l| !l.trim().is_empty()).count().max(1);
                snap.eyebrow = "Copied Files".into();
                snap.text = full.clone();
                snap.meta
                    .push(PreviewMetaRow::new("Files", count.to_string()));
                snap.meta
                    .push(PreviewMetaRow::new("Info", item.subtitle.clone()));
            } else if let Some((r, g, b)) = parse_color(trimmed) {
                let hex = format!("#{r:02X}{g:02X}{b:02X}");
                let rgb = format!("rgb({r}, {g}, {b})");
                let (h, s, l) = rgb_to_hsl(r, g, b);
                let hsl = format!("hsl({h}, {s}%, {l}%)");
                snap.eyebrow = "Color Swatch".into();
                snap.swatch_rgb = Some((r, g, b));
                snap.text = hex.clone();
                snap.meta.push(PreviewMetaRow::new("HEX", hex.clone()));
                snap.meta
                    .push(PreviewMetaRow::new("RGB", format!("{r}, {g}, {b}")));
                snap.meta
                    .push(PreviewMetaRow::new("HSL", format!("{h}°, {s}%, {l}%")));
                snap.meta
                    .push(PreviewMetaRow::new("Info", item.subtitle.clone()));
                snap.chips
                    .push(PreviewChip::new("Copy HEX", ChipAction::Copy(hex)));
                snap.chips
                    .push(PreviewChip::new("Copy RGB", ChipAction::Copy(rgb)));
                snap.chips
                    .push(PreviewChip::new("Copy HSL", ChipAction::Copy(hsl)));
            } else {
                let is_link = looks_like_url(trimmed);
                snap.is_code = looks_like_code(full);
                snap.eyebrow = if is_link {
                    "Copied Link".into()
                } else if snap.is_code {
                    "Code Snippet".into()
                } else {
                    "Clipboard Text".into()
                };
                snap.text = full.clone();
                snap.meta.push(PreviewMetaRow::new(
                    "Characters",
                    full.chars().count().to_string(),
                ));
                snap.meta.push(PreviewMetaRow::new(
                    "Lines",
                    full.lines().count().max(1).to_string(),
                ));
                snap.meta
                    .push(PreviewMetaRow::new("Info", item.subtitle.clone()));
                if is_link {
                    snap.chips
                        .push(PreviewChip::action("Open Link", "open_link"));
                } else {
                    snap.chips.push(PreviewChip::action(
                        "Smart Paste / Translate",
                        "smart_paste",
                    ));
                    snap.chips
                        .push(PreviewChip::action("Paste Plain", "paste_trimmed"));
                }
            }
        }
        _ => {
            snap.text = item.title.clone();
        }
    }

    snap.chips_title = "Quick actions".into();
    snap.chips
        .push(PreviewChip::action("Paste to Active App", "paste"));
    snap.chips
        .push(PreviewChip::action("Copy to Clipboard", "copy"));
    snap.chips.push(PreviewChip::action(pin_label, "pin"));
    snap.chips.push(PreviewChip::action("Delete", "delete"));
    snap
}

fn build_file_inspector(
    item: &ResultItem,
    load: impl FnOnce() -> PreviewContent,
) -> InspectorSnapshot {
    let preview = if matches!(item.preview, PreviewContent::None) {
        load()
    } else {
        item.preview.clone()
    };
    let mut snap = InspectorSnapshot {
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        eyebrow: "File Inspector".into(),
        ..Default::default()
    };
    match preview {
        PreviewContent::Rich {
            title,
            text,
            is_code,
            image_path,
            meta,
        } => {
            snap.title = title;
            snap.copyable = !text.is_empty();
            snap.text = text;
            snap.is_code = is_code;
            snap.image_path = image_path;
            snap.meta = meta;
        }
        PreviewContent::Code { language, content } => {
            snap.eyebrow = format!("Code · {language}");
            snap.copyable = !content.is_empty();
            snap.text = content;
            snap.is_code = true;
        }
        PreviewContent::ImagePath(p) => {
            snap.eyebrow = "Image".into();
            snap.image_path = Some(p);
        }
        PreviewContent::Text(t) | PreviewContent::Markdown(t) => {
            snap.copyable = !t.is_empty();
            snap.text = t;
        }
        _ => {
            snap.icon_source = item.icon.clone();
            snap.icon_key = "files".into();
            snap.meta
                .push(PreviewMetaRow::new("Name", item.title.clone()));
            if !item.subtitle.is_empty() {
                snap.meta
                    .push(PreviewMetaRow::new("Where", item.subtitle.clone()));
            }
        }
    }
    snap
}

fn build_app_inspector(
    storage: &Mutex<Storage>,
    entry: Option<AppEntry>,
    item: &ResultItem,
    settings: &AppSettings,
) -> InspectorSnapshot {
    let (stats, hotkey) = {
        let storage = storage.lock().unwrap_or_else(|e| e.into_inner());
        (
            storage.frecency_stats(&item.id).ok().flatten(),
            storage
                .get_hotkey_for_target("app", &item.id)
                .ok()
                .flatten(),
        )
    };
    let (launches, last_opened) = match stats {
        Some((count, ts)) => (
            format!("{count}×"),
            format_relative_age(now_epoch_secs() - ts),
        ),
        None => ("0×".into(), "Never".into()),
    };
    let hotkey = hotkey.unwrap_or_else(|| "—".into());

    let mut snap = InspectorSnapshot {
        title: item.title.clone(),
        subtitle: "Windows Application".into(),
        eyebrow: "Application".into(),
        icon_source: item.icon.clone(),
        icon_key: "window".into(),
        stats: vec![
            (launches, "Launched".into()),
            (last_opened, "Last opened".into()),
            (hotkey, "Hotkey".into()),
        ],
        ..Default::default()
    };

    if let Some(entry) = entry {
        match entry.target {
            AppLaunchTarget::FilePath(p) => {
                snap.meta.push(PreviewMetaRow::new("Kind", "Desktop App"));
                snap.meta.push(PreviewMetaRow::new(
                    "Path",
                    p.to_string_lossy().into_owned(),
                ));
            }
            AppLaunchTarget::AppsFolderAumid(aumid) => {
                snap.meta
                    .push(PreviewMetaRow::new("Kind", "Microsoft Store"));
                snap.meta.push(PreviewMetaRow::new("App ID", aumid));
            }
        }
    }
    if let Some(al) = settings.aliases.get(&item.id) {
        snap.meta.push(PreviewMetaRow::new("Alias", al.clone()));
    }
    snap.meta.push(PreviewMetaRow::new(
        "Pinned",
        if settings.is_favorite(&item.id) {
            "In Favorites"
        } else {
            "No"
        },
    ));

    snap.chips_title = "Quick actions".into();
    snap.chips
        .push(PreviewChip::action("Open Application", "open"));
    if item.actions.iter().any(|a| a.id == "run_admin") {
        snap.chips
            .push(PreviewChip::action("Run as Administrator", "run_admin"));
    }
    if item.actions.iter().any(|a| a.id == "reveal") {
        snap.chips
            .push(PreviewChip::action("Reveal in Explorer", "reveal"));
    }
    snap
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
            snap.stats = vec![
                (format_count_compact(st.file_count), "Indexed".into()),
                (
                    if st.is_ntfs_service {
                        "NTFS".into()
                    } else {
                        "Local".into()
                    },
                    "Engine".into(),
                ),
                (
                    if st.is_indexing {
                        "Scanning".into()
                    } else {
                        "Ready".into()
                    },
                    "Status".into(),
                ),
            ];
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Open Search Files", "run"));
            snap.chips.push(PreviewChip::new(
                "Prefix shortcut: f <query>",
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
        "mode:kill_process" => {
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(PreviewChip::action("Open Running Processes", "run"));
            snap.chips.push(PreviewChip::new(
                "Prefix shortcut: kill <name>",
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

fn build_process_inspector(item: &ResultItem) -> InspectorSnapshot {
    let mut stats = Vec::new();
    let mut meta = Vec::new();
    let mut text = String::new();
    if let PreviewContent::Rich {
        text: win_title,
        meta: rows,
        ..
    } = &item.preview
    {
        text = win_title.clone();
        for row in rows {
            match row.label.as_str() {
                "Memory" | "Processes" | "PID" if stats.len() < 3 => {
                    stats.push((row.value.clone(), row.label.clone()));
                }
                _ => meta.push(row.clone()),
            }
        }
    }

    let primary_label = item
        .actions
        .first()
        .map(|a| a.title.clone())
        .unwrap_or_else(|| "Kill Process".into());
    let mut chips = vec![PreviewChip::action(primary_label, "kill")];
    if let Some(kill_all) = item.actions.iter().find(|a| a.id == "kill_all") {
        chips.push(PreviewChip::action(kill_all.title.clone(), "kill_all"));
    }
    if let Some(kill_single) = item.actions.iter().find(|a| a.id == "kill_single") {
        chips.push(PreviewChip::action(
            kill_single.title.clone(),
            "kill_single",
        ));
    }
    chips.push(PreviewChip::action("Copy PID", "copy_pid"));
    if item.actions.iter().any(|a| a.id == "reveal") {
        chips.push(PreviewChip::action("Reveal in Explorer", "reveal"));
    }

    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        eyebrow: "Running Process".into(),
        text,
        icon_source: item.icon.clone(),
        icon_key: "kill".into(),
        stats,
        meta,
        chips_title: "Process actions".into(),
        chips,
        ..Default::default()
    }
}

fn build_smart_paste_inspector(item: &ResultItem) -> InspectorSnapshot {
    // The provider owns preview limits. For pending translations this is the worker's full input.
    let (text, meta) = match &item.preview {
        PreviewContent::Rich { text, meta, .. } => (text.clone(), meta.clone()),
        _ => (String::new(), Vec::new()),
    };
    let loading = item.id == crate::providers::smart_paste::ITEM_TRANSLATE_FAST
        && meta
            .iter()
            .any(|r| r.label == "Status" && r.value.contains("Translating"));
    let eyebrow = match item.badge.as_str() {
        "Fast" => "Smart Paste · Translate",
        "Offline" => "Smart Paste · Offline",
        "AI" => "Smart Paste · AI",
        _ => "Smart Paste",
    };

    let copyable = !loading && !text.is_empty();
    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: item.subtitle.clone(),
        eyebrow: eyebrow.into(),
        text,
        is_hero_text: true,
        copyable,
        loading,
        meta,
        chips_title: "Quick actions".into(),
        chips: vec![
            PreviewChip::action("Paste to Active App", "paste"),
            PreviewChip::action("Copy Transformed Text", "copy"),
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

pub fn format_value_with_commas(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((head, tail)) = trimmed.split_once(' ') {
        let formatted_head = format_number_commas(head);
        if formatted_head != head {
            return format!("{formatted_head} {tail}");
        }
    }
    format_number_commas(trimmed)
}

pub fn format_number_commas(raw: &str) -> String {
    let s = raw.trim();
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        ("-", r)
    } else {
        ("", s)
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return s.to_string();
    }
    if int_part.len() <= 3 {
        return s.to_string();
    }
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (i, ch) in int_part.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let int_fmt: String = grouped.chars().rev().collect();
    match frac_part {
        Some(f) => format!("{sign}{int_fmt}.{f}"),
        None => format!("{sign}{int_fmt}"),
    }
}

pub fn parse_ai_markdown_blocks(input: &str) -> Vec<(String, bool)> {
    let mut blocks: Vec<(String, bool)> = Vec::new();
    let mut in_code = false;
    let mut buf = String::new();

    let push_buf = |blocks: &mut Vec<(String, bool)>, buf: &mut String, is_code: bool| {
        if is_code {
            let trimmed = buf.trim_matches(['\r', '\n']);
            if !trimmed.is_empty() {
                blocks.push((trimmed.to_string(), true));
            }
        } else {
            let trimmed = buf.trim();
            if !trimmed.is_empty() {
                blocks.push((trimmed.to_string(), false));
            }
        }
        buf.clear();
    };

    for line in input.lines() {
        if line.trim_start().starts_with("```") {
            push_buf(&mut blocks, &mut buf, in_code);
            in_code = !in_code;
            continue;
        }
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(line);
    }
    push_buf(&mut blocks, &mut buf, in_code);
    blocks
}

fn format_count_compact(n: u64) -> String {
    format_number_commas(&n.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::core::types::{ActionItem, QueryContext, ViewMode};
    use crate::extensions::ai_chat::{AiBackend, AiConfig};
    use crate::providers::{Provider, smart_paste};
    use std::sync::{Arc, RwLock, atomic::AtomicU64};

    fn item(provider_id: &'static str, title: &str, preview: PreviewContent) -> ResultItem {
        ResultItem {
            id: format!("{provider_id}:1"),
            provider_id,
            title: title.into(),
            subtitle: "detail".into(),
            badge: String::new(),
            icon: IconSource::None,
            score: 0,
            preview,
            actions: vec![],
            keywords: vec![],
        }
    }

    fn rich(text: &str, rows: &[(&str, &str)]) -> PreviewContent {
        PreviewContent::Rich {
            title: "Preview".into(),
            text: text.into(),
            is_code: true,
            image_path: None,
            meta: rows
                .iter()
                .map(|&(k, v)| PreviewMetaRow::new(k, v))
                .collect(),
        }
    }

    fn app(id: &str) -> AppEntry {
        AppEntry {
            id: id.into(),
            name: "Example App".into(),
            subtitle: String::new(),
            target: AppLaunchTarget::AppsFolderAumid("Store!Example".into()),
            keywords: vec![],
        }
    }

    fn actions(snap: &InspectorSnapshot) -> Vec<&str> {
        snap.chips
            .iter()
            .map(|chip| match chip.action {
                ChipAction::Action(id) => id,
                _ => panic!("unexpected chip {chip:?}"),
            })
            .collect()
    }

    #[test]
    fn dock_preserves_starter_order_target_ids_and_slot_hints() {
        let starters = dock_candidates(&[], |_| None);
        assert_eq!(
            starters.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            [
                "mode:ai_chat",
                "mode:files",
                "mode:clipboard",
                "mode:window_mgr",
                "sys:settings"
            ]
        );
        let favorites = ["missing", "apps:1", "mode:files"].map(String::from);
        let rows = dock_candidates(&favorites, |id| (id == "apps:1").then(|| app(id)));
        assert_eq!(
            rows.iter()
                .map(|c| c.slot_hint.as_str())
                .collect::<Vec<_>>(),
            ["Alt 1", "Alt 2", "Alt 3", "Alt 4", "Alt 5"]
        );
        assert!(
            matches!(&rows[0].icon_source, IconSource::ShellPath(p) if p == r"shell:AppsFolder\Store!Example")
        );
        assert_eq!(
            rows.into_iter()
                .map(DockCandidate::into_launch_target)
                .collect::<Vec<_>>(),
            [
                ("apps:1".into(), "apps"),
                ("mode:files".into(), "system_commands"),
                ("mode:ai_chat".into(), "system_commands"),
                ("mode:clipboard".into(), "system_commands"),
                ("mode:window_mgr".into(), "system_commands")
            ]
        );
        let full = [
            "sys:lock",
            "sys:sleep",
            "mode:snippets",
            "mode:quicklinks",
            "mode:kill_process",
            "sys:settings",
        ]
        .map(String::from);
        let rows = dock_candidates(&full, |_| None);
        assert_eq!(
            rows.into_iter().map(|c| c.id).collect::<Vec<_>>(),
            full[..5]
        );
    }

    #[test]
    fn application_snapshot_shows_usage_alias_favorite_and_available_actions() {
        let mut result = item("apps", "Example", PreviewContent::None);
        result.actions.push(ActionItem::new("reveal", "Show", ""));
        let storage = Storage::open_in_memory().unwrap();
        storage.record_launch(&result.id).unwrap();
        let mut settings = AppSettings::default();
        settings.aliases.insert(result.id.clone(), "ex".into());
        settings.favorites.push(result.id.clone());
        let snap = build_app_inspector(
            &Mutex::new(storage),
            Some(app(&result.id)),
            &result,
            &settings,
        );
        assert_eq!(snap.eyebrow, "Application");
        assert_eq!(snap.stats[0].0, "1×");
        assert_eq!(snap.stats[2].0, "—");
        assert_eq!(
            snap.meta
                .iter()
                .map(|r| (r.label.as_str(), r.value.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Kind", "Microsoft Store"),
                ("App ID", "Store!Example"),
                ("Alias", "ex"),
                ("Pinned", "In Favorites")
            ]
        );
        assert_eq!(actions(&snap), ["open", "reveal"]);
    }

    #[test]
    fn poisoned_storage_still_provides_launch_stats_and_rates() {
        let storage = Mutex::new(Storage::open_in_memory().unwrap());
        let app = item("apps", "Example", PreviewContent::None);
        let _ = std::panic::catch_unwind(|| {
            let db = storage.lock().unwrap();
            db.record_launch(&app.id).unwrap();
            db.upsert_currency_rates_batch(&[("EUR", 0.5)], 0).unwrap();
            panic!("poison the test mutex");
        });
        assert!(storage.is_poisoned());
        let snap = build_app_inspector(&storage, None, &app, &AppSettings::default());
        assert_eq!(snap.stats[0].0, "1×");
        let calc = item("calculator", "1 EUR", PreviewContent::None);
        assert_eq!(
            build_calculator_inspector(&storage, &calc).meta[0].value,
            "2.00"
        );
    }

    #[test]
    fn files_prefer_embedded_preview_and_load_missing_content() {
        let mut result = item("files", "a.rs", rich("fn main() {}", &[("Size", "12 B")]));
        let snap = build_file_inspector(&result, || panic!("unexpected file read"));
        assert_eq!(snap.title, "Preview");
        assert_eq!(snap.text, "fn main() {}");
        assert!(snap.copyable && snap.is_code);
        assert_eq!(snap.meta[0].value, "12 B");
        result.preview = PreviewContent::None;
        let snap = build_file_inspector(&result, || PreviewContent::ImagePath("a.png".into()));
        assert_eq!(snap.image_path, Some("a.png".into()));
        assert!(!snap.copyable);
        let snap = build_file_inspector(&result, || PreviewContent::None);
        assert_eq!(snap.icon_key, "files");
        assert_eq!(snap.meta[1].value, result.subtitle);
    }

    #[test]
    fn calculator_preserves_raw_copy_text_numeric_breakdown_and_cached_rates() {
        let storage = Storage::open_in_memory().unwrap();
        storage
            .upsert_currency_rates_batch(&[("EUR", 0.5), ("JPY", 150.0)], 0)
            .unwrap();
        let storage = Mutex::new(storage);
        let calculate = |title| {
            build_calculator_inspector(&storage, &item("calculator", title, PreviewContent::None))
        };
        let number = calculate("4096");
        assert_eq!(number.big_value, "4,096");
        assert_eq!(number.text, "4096");
        assert!(number.copyable);
        assert_eq!(number.meta[0].value, "0x1000");
        assert_eq!(number.meta[1].value, "1000000000000");
        assert_eq!(actions(&number), ["copy", "paste"]);
        let currency = calculate("1000 EUR");
        assert_eq!(currency.eyebrow, "Currency");
        assert_eq!(currency.big_value, "1,000 EUR");
        assert_eq!(
            currency
                .meta
                .iter()
                .map(|r| r.value.as_str())
                .collect::<Vec<_>>(),
            ["2,000.00", "300,000", "Cached FX rates"]
        );
        assert_eq!(actions(&currency), ["copy", "paste"]);
    }

    #[test]
    fn smart_paste_uses_provider_preview_and_keeps_full_translation_input() {
        let provider = smart_paste::SmartPasteProvider::new(Arc::new(RwLock::new(
            AiConfig::for_backend(AiBackend::Ollama),
        )));
        let query = "試".repeat(2049);
        let results = provider.query(&QueryContext {
            raw_query: format!("sp {query}"),
            query: query.clone(),
            mode: ViewMode::SmartPaste,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: Default::default(),
        });
        let preview =
            |id: &str| build_smart_paste_inspector(results.iter().find(|i| i.id == id).unwrap());
        let fast = preview(smart_paste::ITEM_TRANSLATE_FAST);
        assert_eq!(fast.text, query);
        assert!(fast.loading && fast.is_hero_text && !fast.copyable);
        assert_eq!(actions(&fast), ["paste", "copy"]);
        let clean = preview(smart_paste::ITEM_CLEAN_TEXT);
        assert_eq!(clean.eyebrow, "Smart Paste · Offline");
        assert!(clean.copyable && !clean.loading);
        assert!(clean.text.ends_with('…'));
        assert_eq!(
            preview(smart_paste::ITEM_TRANSLATE_AI).eyebrow,
            "Smart Paste · AI"
        );
    }

    #[test]
    fn kill_process_promotes_stats_and_preserves_group_actions() {
        let mut result = item(
            "kill_process",
            "Editor",
            rich(
                "Active document",
                &[
                    ("Memory", "80 MB"),
                    ("Path", "editor.exe"),
                    ("Processes", "3"),
                    ("PID", "42"),
                ],
            ),
        );
        result.actions = ["kill", "kill_single", "kill_all", "reveal"]
            .map(|id| ActionItem::new(id, id, ""))
            .into();
        let snap = build_process_inspector(&result);
        assert_eq!(snap.text, "Active document");
        assert_eq!(
            snap.stats
                .iter()
                .map(|(v, _)| v.as_str())
                .collect::<Vec<_>>(),
            ["80 MB", "3", "42"]
        );
        assert_eq!(snap.meta.len(), 1);
        assert_eq!(snap.meta[0].value, "editor.exe");
        assert_eq!(
            actions(&snap),
            ["kill", "kill_all", "kill_single", "copy_pid", "reveal"]
        );
    }

    fn clip(kind: &str, text: &str) -> ClipboardEntry {
        ClipboardEntry {
            id: 1,
            hash: "h".into(),
            kind: kind.into(),
            text_content: Some(text.into()),
            image_path: None,
            preview_text: text.into(),
            pinned: false,
            created_at: 0,
            last_copied_at: 0,
            source_app: None,
        }
    }

    #[test]
    fn classifies_clipboard_entries_into_filters() {
        assert_eq!(
            classify_clipboard_entry(&clip("image", "img")),
            ClipboardFilter::Images
        );
        assert_eq!(
            classify_clipboard_entry(&clip("files", r"C:\a.txt")),
            ClipboardFilter::Files
        );
        assert_eq!(
            classify_clipboard_entry(&clip("text", "#60CDFF")),
            ClipboardFilter::Colors
        );
        assert_eq!(
            classify_clipboard_entry(&clip("text", "rgb(96, 205, 255)")),
            ClipboardFilter::Colors
        );
        assert_eq!(
            classify_clipboard_entry(&clip("text", "https://github.com/braces157/wincast")),
            ClipboardFilter::Links
        );
        assert_eq!(
            classify_clipboard_entry(&clip("text", "hello world")),
            ClipboardFilter::Text
        );
        assert_eq!(ClipboardFilter::All.cycle(true), ClipboardFilter::Text);
        assert_eq!(ClipboardFilter::Links.cycle(true), ClipboardFilter::Files);
        assert_eq!(ClipboardFilter::Files.cycle(true), ClipboardFilter::All);
        assert_eq!(ClipboardFilter::All.cycle(false), ClipboardFilter::Files);
    }

    #[test]
    fn builds_context_aware_clipboard_inspector_chips() {
        let mk_item =
            |preview: PreviewContent, icon: IconSource, badge: &str, pinned: bool| ResultItem {
                id: "clip:1".into(),
                provider_id: "clipboard",
                title: "sample".into(),
                subtitle: "Code · just now".into(),
                badge: badge.into(),
                icon,
                score: 1000,
                preview,
                actions: vec![ActionItem::new(
                    "pin",
                    if pinned { "Unpin" } else { "Pin" },
                    "Ctrl+Shift+P",
                )],
                keywords: Vec::new(),
            };

        let link = build_clipboard_inspector(&mk_item(
            PreviewContent::Text("https://example.com".into()),
            IconSource::Symbol("quicklinks".into()),
            "Link",
            false,
        ));
        assert_eq!(link.eyebrow, "Copied Link");
        assert_eq!(link.text, "https://example.com");
        assert!(
            link.chips
                .contains(&PreviewChip::action("Open Link", "open_link"))
        );
        assert!(link.chips.contains(&PreviewChip::action("Pin", "pin")));
        assert!(
            link.chips
                .contains(&PreviewChip::action("Delete", "delete"))
        );

        let color = build_clipboard_inspector(&mk_item(
            PreviewContent::Text("#60CDFF".into()),
            IconSource::Symbol("theme".into()),
            "Color",
            true,
        ));
        assert_eq!(color.swatch_rgb, Some((96, 205, 255)));
        assert_eq!(color.text, "#60CDFF");
        assert_eq!(
            color.chips[0],
            PreviewChip::new("Copy HEX", ChipAction::Copy("#60CDFF".into()))
        );
        assert_eq!(
            color.chips[1],
            PreviewChip::new("Copy RGB", ChipAction::Copy("rgb(96, 205, 255)".into()))
        );
        assert_eq!(color.chips[2].label, "Copy HSL");
        assert!(matches!(&color.chips[2].action, ChipAction::Copy(hsl) if hsl.starts_with("hsl(")));
        assert!(color.chips.contains(&PreviewChip::action("Unpin", "pin")));

        let img = build_clipboard_inspector(&mk_item(
            PreviewContent::ImagePath(PathBuf::from("a.png")),
            IconSource::PngPath(PathBuf::from("a.png")),
            "Image",
            false,
        ));
        assert_eq!(img.image_path, Some("a.png".into()));
        let missing = build_clipboard_inspector(&mk_item(
            PreviewContent::ImagePath(PathBuf::new()),
            IconSource::None,
            "Image",
            false,
        ));
        assert!(missing.image_path.is_none());
        assert_eq!(missing.meta[0].value, "PNG Image (Missing)");
        assert!(!actions(&missing).contains(&"open_image"));
        assert!(
            img.chips
                .contains(&PreviewChip::action("Open Image", "open_image"))
        );

        let text = build_clipboard_inspector(&mk_item(
            PreviewContent::Text("hello\nworld".into()),
            IconSource::Symbol("clipboard".into()),
            "Text",
            false,
        ));
        assert!(
            text.chips
                .contains(&PreviewChip::action("Paste Plain", "paste_trimmed"))
        );
    }

    #[test]
    fn detects_code() {
        assert!(looks_like_code("cargo build --release"));
        assert!(!looks_like_code("Meeting moved to 3pm"));
    }

    #[test]
    fn formats_relative_age_counts_numbers_and_ai_blocks() {
        assert_eq!(format_relative_age(10), "just now");
        assert_eq!(format_relative_age(180), "3m ago");
        assert_eq!(format_relative_age(7200), "2h ago");
        assert_eq!(format_relative_age(172_800), "2d ago");
        assert_eq!(format_count_compact(412880), "412,880");
        assert_eq!(format_value_with_commas("2541000 VND"), "2,541,000 VND");
        assert_eq!(format_number_commas("-12500.50"), "-12,500.50");
        let blocks = parse_ai_markdown_blocks("Run this:\n```ps1\nGet-Process\n```\nDone.");
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0], ("Run this:".into(), false));
        assert_eq!(blocks[1], ("Get-Process".into(), true));
        assert_eq!(blocks[2], ("Done.".into(), false));
    }

    #[test]
    fn truncates_long_dock_titles_cleanly() {
        assert_eq!(truncate_dock_title("Antigravity"), "Antigravity");
        assert_eq!(truncate_dock_title("Windows Terminal"), "Windows Terminal");
        assert_eq!(
            truncate_dock_title("Discord Phoenix (Development)"),
            "Discord Phoenix…"
        );
        assert_eq!(truncate_dock_title("Some Long App (Dev)"), "Some Long App…");
        assert_eq!(truncate_dock_title("  Files  "), "Files");
    }
}
