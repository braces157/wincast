use std::path::PathBuf;

use crate::app_state::SharedRuntime;
use crate::core::settings::AppSettings;
use crate::core::storage::now_epoch_secs;
use crate::core::types::{
    ClipboardEntry, ClipboardFilter, IconSource, PreviewContent, PreviewMetaRow, ResultItem,
};
use crate::providers::apps::AppLaunchTarget;
use crate::providers::utilities::{parse_color, rgb_to_hsl};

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
    pub chips: Vec<(String, String, String)>,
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

pub fn clipboard_entry_color(entry: &ClipboardEntry) -> Option<(u8, u8, u8)> {
    if entry.kind == "image" || entry.kind == "files" {
        return None;
    }
    let body = entry
        .text_content
        .as_deref()
        .unwrap_or(entry.preview_text.as_str())
        .trim();
    parse_color(body)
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
    const MAX_DOCK: usize = 5;
    let mut out: Vec<DockCandidate> = Vec::with_capacity(MAX_DOCK);
    let mut seen: Vec<String> = Vec::new();

    for fav_id in &settings.favorites {
        if out.len() >= MAX_DOCK {
            break;
        }
        if let Some(mut cand) = resolve_dock_candidate(rt, fav_id) {
            cand.title = truncate_dock_title(&cand.title);
            cand.slot_hint = format!("Alt {}", out.len() + 1);
            seen.push(cand.id.clone());
            out.push(cand);
        }
    }

    // Fill remaining slots with signature Wincast tools so Day-1 users have an immediately rich dock.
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
        if seen.iter().any(|s| s == id) {
            continue;
        }
        if let Some(mut cand) = resolve_dock_candidate(rt, id) {
            cand.title = truncate_dock_title(&cand.title);
            cand.slot_hint = format!("Alt {}", out.len() + 1);
            seen.push(cand.id.clone());
            out.push(cand);
        }
    }

    out
}

fn resolve_dock_candidate(rt: &SharedRuntime, id: &str) -> Option<DockCandidate> {
    if let Some(app) = rt.apps.find_entry_by_id(id) {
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
        "calculator" => build_calculator_inspector(rt, item),
        "clipboard" => build_clipboard_inspector(item),
        "files" => build_file_inspector(rt, item),
        "apps" => build_app_inspector(rt, item, settings),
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

fn build_calculator_inspector(rt: &SharedRuntime, item: &ResultItem) -> InspectorSnapshot {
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
        if let Ok(guard) = rt.storage.lock()
            && let Ok(rates) = guard.get_currency_rates()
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
        snap.chips_title = "Quick actions".into();
        snap.chips
            .push(("Copy Result".into(), "action".into(), "copy".into()));
        snap.chips
            .push(("Paste Result".into(), "action".into(), "paste".into()));
        return snap;
    }

    // Numeric breakdown (Hex / Binary / Scientific / Rounded)
    if let Ok(num) = item.title.replace(',', "").parse::<f64>()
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
    snap.chips
        .push(("Copy Result".into(), "action".into(), "copy".into()));
    snap.chips
        .push(("Paste Result".into(), "action".into(), "paste".into()));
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
                    .push(("Open Image".into(), "action".into(), "open_image".into()));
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
                snap.chips.push(("Copy HEX".into(), "copy".into(), hex));
                snap.chips.push(("Copy RGB".into(), "copy".into(), rgb));
                snap.chips.push(("Copy HSL".into(), "copy".into(), hsl));
            } else {
                let is_link = looks_like_url(trimmed);
                snap.eyebrow = if is_link {
                    "Copied Link".into()
                } else if looks_like_code(full) {
                    "Code Snippet".into()
                } else {
                    "Clipboard Text".into()
                };
                snap.text = full.clone();
                snap.is_code = looks_like_code(full);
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
                        .push(("Open Link".into(), "action".into(), "open_link".into()));
                } else {
                    snap.chips.push((
                        "Smart Paste / Translate".into(),
                        "action".into(),
                        "smart_paste".into(),
                    ));
                    snap.chips.push((
                        "Paste Plain".into(),
                        "action".into(),
                        "paste_trimmed".into(),
                    ));
                }
            }
        }
        _ => {
            snap.text = item.title.clone();
        }
    }

    snap.chips_title = "Quick actions".into();
    snap.chips.push((
        "Paste to Active App".into(),
        "action".into(),
        "paste".into(),
    ));
    snap.chips
        .push(("Copy to Clipboard".into(), "action".into(), "copy".into()));
    snap.chips
        .push((pin_label.into(), "action".into(), "pin".into()));
    snap.chips
        .push(("Delete".into(), "action".into(), "delete".into()));
    snap
}

fn build_file_inspector(rt: &SharedRuntime, item: &ResultItem) -> InspectorSnapshot {
    let preview = if matches!(item.preview, PreviewContent::None) {
        rt.engine.build_preview(item.provider_id, &item.id)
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
    rt: &SharedRuntime,
    item: &ResultItem,
    settings: &AppSettings,
) -> InspectorSnapshot {
    let (launches, last_opened, hotkey) = rt
        .storage
        .lock()
        .ok()
        .map(|s| {
            let stats = s.frecency_stats(&item.id).ok().flatten();
            let hk = s.get_hotkey_for_target("app", &item.id).ok().flatten();
            match stats {
                Some((l, ts)) => (
                    format!("{l}×"),
                    format_relative_age(now_epoch_secs() - ts),
                    hk.unwrap_or_else(|| "—".into()),
                ),
                None => (
                    "0×".into(),
                    "Never".into(),
                    hk.unwrap_or_else(|| "—".into()),
                ),
            }
        })
        .unwrap_or_else(|| ("0×".into(), "Never".into(), "—".into()));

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

    if let Some(entry) = rt.apps.find_entry_by_id(&item.id) {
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
        .push(("Open Application".into(), "action".into(), "open".into()));
    if item.actions.iter().any(|a| a.id == "run_admin") {
        snap.chips.push((
            "Run as Administrator".into(),
            "action".into(),
            "run_admin".into(),
        ));
    }
    if item.actions.iter().any(|a| a.id == "reveal") {
        snap.chips.push((
            "Reveal in Explorer".into(),
            "action".into(),
            "reveal".into(),
        ));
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
                .push(("Open Search Files".into(), "action".into(), "run".into()));
            snap.chips.push((
                "Prefix shortcut: f <query>".into(),
                "query".into(),
                "f ".into(),
            ));
        }
        "mode:clipboard" => {
            if let Ok(guard) = rt.storage.lock() {
                let (total, pinned) = guard.clipboard_counts().unwrap_or((0, 0));
                snap.stats = vec![
                    (total.to_string(), "Saved".into()),
                    (pinned.to_string(), "Pinned".into()),
                    (settings.clipboard_max_items.to_string(), "Limit".into()),
                ];
                if let Ok(latest) = guard.list_clipboard_summaries(3) {
                    for (i, c) in latest.iter().enumerate() {
                        snap.meta.push(PreviewMetaRow::new(
                            format!("Recent {}", i + 1),
                            c.preview_text.clone(),
                        ));
                    }
                }
            }
            snap.chips_title = "Quick actions".into();
            snap.chips.push((
                "Open Clipboard History".into(),
                "action".into(),
                "run".into(),
            ));
        }
        "mode:ai_chat" => {
            let cfg = rt.ai_config.read().map(|c| c.clone()).ok();
            if let Some(c) = cfg {
                snap.subtitle = format!("{} · {}", c.backend.as_str(), c.model);
            }
            snap.chips_title = "Try asking".into();
            snap.chips.push((
                "Summarize my clipboard".into(),
                "ai".into(),
                "Summarize my clipboard concisely in bullet points.".into(),
            ));
            snap.chips.push((
                "Find what uses port 3000 on Windows".into(),
                "ai".into(),
                "What PowerShell command shows what process uses port 3000 on Windows?".into(),
            ));
            snap.chips.push((
                "Write a crisp git commit message".into(),
                "ai".into(),
                "Write a crisp conventional git commit message template.".into(),
            ));
        }
        "mode:quicklinks" => {
            if let Ok(guard) = rt.storage.lock()
                && let Ok(links) = guard.list_quicklinks()
            {
                snap.subtitle = format!("{} quicklinks saved", links.len());
                for ql in links.into_iter().take(4) {
                    snap.meta.push(PreviewMetaRow::new(ql.keyword, ql.name));
                }
            }
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(("Browse Quicklinks".into(), "action".into(), "run".into()));
        }
        "mode:snippets" => {
            if let Ok(guard) = rt.storage.lock()
                && let Ok(snips) = guard.list_snippets()
            {
                snap.subtitle = format!("{} snippets saved", snips.len());
                for sn in snips.into_iter().take(4) {
                    snap.meta.push(PreviewMetaRow::new(sn.keyword, sn.name));
                }
            }
            snap.chips_title = "Quick actions".into();
            snap.chips
                .push(("Browse Snippets".into(), "action".into(), "run".into()));
        }
        "mode:window_mgr" => {
            snap.chips_title = "Instant layouts & desktops".into();
            snap.chips
                .push(("Left Half".into(), "snap".into(), "wm:left_half".into()));
            snap.chips
                .push(("Right Half".into(), "snap".into(), "wm:right_half".into()));
            snap.chips
                .push(("Center (70%)".into(), "snap".into(), "wm:center_70".into()));
            snap.chips
                .push(("Maximize".into(), "snap".into(), "wm:maximize".into()));
            snap.chips.push((
                "Prev Desktop".into(),
                "snap".into(),
                "wm:prev_desktop".into(),
            ));
            snap.chips.push((
                "Next Desktop".into(),
                "snap".into(),
                "wm:next_desktop".into(),
            ));
        }
        "mode:kill_process" => {
            snap.chips_title = "Quick actions".into();
            snap.chips.push((
                "Open Running Processes".into(),
                "action".into(),
                "run".into(),
            ));
            snap.chips.push((
                "Prefix shortcut: kill <name>".into(),
                "query".into(),
                "kill ".into(),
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
            snap.chips
                .push(("Open Settings".into(), "action".into(), "run".into()));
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
                ("Copy HEX".into(), "action".into(), "copy".into()),
                ("Paste Value".into(), "action".into(), "paste".into()),
            ],
            ..Default::default()
        };
    }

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
            ("Focus Window".into(), "action".into(), "focus".into()),
            ("Close Window".into(), "action".into(), "close".into()),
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
    let mut chips = vec![(primary_label, "action".into(), "kill".into())];
    if let Some(kill_all) = item.actions.iter().find(|a| a.id == "kill_all") {
        chips.push((kill_all.title.clone(), "action".into(), "kill_all".into()));
    }
    if let Some(kill_single) = item.actions.iter().find(|a| a.id == "kill_single") {
        chips.push((
            kill_single.title.clone(),
            "action".into(),
            "kill_single".into(),
        ));
    }
    chips.push(("Copy PID".into(), "action".into(), "copy_pid".into()));
    if item.actions.iter().any(|a| a.id == "reveal") {
        chips.push((
            "Reveal in Explorer".into(),
            "action".into(),
            "reveal".into(),
        ));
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
    let mut text = String::new();
    let mut meta = Vec::new();
    if let PreviewContent::Rich {
        text: body,
        meta: rows,
        ..
    } = &item.preview
    {
        text = body.clone();
        meta = rows.clone();
    }
    let loading = meta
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
            (
                "Paste to Active App".into(),
                "action".into(),
                "paste".into(),
            ),
            (
                "Copy Transformed Text".into(),
                "action".into(),
                "copy".into(),
            ),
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
        chips: vec![(
            if is_desktop {
                item.title.clone()
            } else {
                format!("Snap: {}", item.title)
            },
            "action".into(),
            "snap".into(),
        )],
        ..Default::default()
    }
}

fn build_ai_command_inspector(rt: &SharedRuntime, item: &ResultItem) -> InspectorSnapshot {
    let model = rt
        .ai_config
        .read()
        .map(|c| format!("{} · {}", c.backend.as_str(), c.model))
        .unwrap_or_else(|_| "AI".into());
    InspectorSnapshot {
        title: item.title.clone(),
        subtitle: model,
        eyebrow: "Wincast AI".into(),
        text: item.subtitle.clone(),
        icon_key: "ai".into(),
        chips_title: "Try asking".into(),
        chips: vec![
            ("Run this command".into(), "action".into(), "ask".into()),
            (
                "Port 3000 process on Windows?".into(),
                "ai".into(),
                "What PowerShell command shows what process uses port 3000 on Windows?".into(),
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
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        use crate::core::types::ActionItem;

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
        assert!(
            link.chips
                .iter()
                .any(|c| c == &("Open Link".into(), "action".into(), "open_link".into()))
        );
        assert!(
            link.chips
                .iter()
                .any(|c| c == &("Pin".into(), "action".into(), "pin".into()))
        );
        assert!(
            link.chips
                .iter()
                .any(|c| c == &("Delete".into(), "action".into(), "delete".into()))
        );

        let color = build_clipboard_inspector(&mk_item(
            PreviewContent::Text("#60CDFF".into()),
            IconSource::Symbol("theme".into()),
            "Color",
            true,
        ));
        assert!(
            color
                .chips
                .iter()
                .any(|c| c.0 == "Copy HEX" && c.1 == "copy" && c.2 == "#60CDFF")
        );
        assert!(
            color
                .chips
                .iter()
                .any(|c| c.0 == "Copy RGB" && c.1 == "copy")
        );
        assert!(
            color
                .chips
                .iter()
                .any(|c| c.0 == "Copy HSL" && c.1 == "copy")
        );
        assert!(
            color
                .chips
                .iter()
                .any(|c| c == &("Unpin".into(), "action".into(), "pin".into()))
        );

        let img = build_clipboard_inspector(&mk_item(
            PreviewContent::ImagePath(PathBuf::from("a.png")),
            IconSource::PngPath(PathBuf::from("a.png")),
            "Image",
            false,
        ));
        assert!(
            img.chips
                .iter()
                .any(|c| c == &("Open Image".into(), "action".into(), "open_image".into()))
        );

        let text = build_clipboard_inspector(&mk_item(
            PreviewContent::Text("hello\nworld".into()),
            IconSource::Symbol("clipboard".into()),
            "Text",
            false,
        ));
        assert!(text.chips.iter().any(|c| c
            == &(
                "Paste Plain".into(),
                "action".into(),
                "paste_trimmed".into()
            )));
    }

    #[test]
    fn extracts_clipboard_color_and_detects_code() {
        assert_eq!(
            clipboard_entry_color(&clip("text", "#6E8BFF")),
            Some((0x6E, 0x8B, 0xFF))
        );
        assert_eq!(clipboard_entry_color(&clip("image", "#6E8BFF")), None);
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
