use std::sync::Mutex;

use crate::core::settings::AppSettings;
use crate::core::storage::{Storage, now_epoch_secs};
use crate::core::types::{IconSource, PreviewContent, PreviewMetaRow, ResultItem};
use crate::providers::apps::{AppEntry, AppLaunchTarget};
use crate::providers::utilities::{parse_color, rgb_to_hsl};

use super::{
    ChipAction, InspectorSnapshot, PreviewChip, format_number_commas, format_relative_age,
    format_value_with_commas, looks_like_code, looks_like_url,
};

pub(super) fn build_calculator_inspector(
    storage: &Mutex<Storage>,
    item: &ResultItem,
) -> InspectorSnapshot {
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

pub(super) fn build_clipboard_inspector(item: &ResultItem) -> InspectorSnapshot {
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

pub(super) fn build_file_inspector(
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

pub(super) fn build_app_inspector(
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

pub(super) fn build_process_inspector(item: &ResultItem) -> InspectorSnapshot {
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

pub(super) fn build_smart_paste_inspector(item: &ResultItem) -> InspectorSnapshot {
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
