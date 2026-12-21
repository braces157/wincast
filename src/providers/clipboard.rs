use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};

use crate::core::settings::AppSettings;
use crate::core::storage::{ClipboardEntry, Storage, now_epoch_secs};
use crate::core::types::{
    ActionItem, ClipboardFilter, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext,
    ResultItem, ViewMode,
};
use crate::inspector::classify_clipboard_entry;
use crate::platform::launch::open_on_monitor;
use crate::platform::paste::{
    copy_files_to_clipboard, copy_image_to_clipboard, copy_text_to_clipboard,
};
use crate::providers::Provider;
use crate::providers::utilities::{parse_color, rgb_to_hsl};

const MAX_RESULTS: usize = 50;
const UNFILTERED_QUERY_LIMIT: usize = 100;
const MAX_PREVIEW_CHARS: usize = 4096;

pub struct ClipboardProvider {
    storage: Arc<Mutex<Storage>>,
}

impl ClipboardProvider {
    pub fn new(storage: Arc<Mutex<Storage>>) -> Self {
        Self { storage }
    }
}

impl Provider for ClipboardProvider {
    fn id(&self) -> &'static str {
        "clipboard"
    }

    fn prefix(&self) -> Option<&'static str> {
        Some("cb ")
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Clipboard)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if ctx.is_cancelled() {
            return Vec::new();
        }
        let search_term = match &ctx.mode {
            ViewMode::Clipboard => ctx.query.trim().to_lowercase(),
            ViewMode::Root => {
                let raw = ctx.raw_query.trim_start();
                if let Some(rest) = strip_prefix_ci(raw, "cb ") {
                    rest.trim().to_lowercase()
                } else {
                    return Vec::new();
                }
            }
            _ => return Vec::new(),
        };

        let active_filter = if matches!(ctx.mode, ViewMode::Clipboard) {
            ctx.prefs.clipboard_filter
        } else {
            ClipboardFilter::All
        };
        let entries = {
            let Ok(storage) = self.storage.lock() else {
                return Vec::new();
            };
            let limit = if active_filter == ClipboardFilter::All {
                UNFILTERED_QUERY_LIMIT
            } else {
                // Include all currently retained rows so recently unpinned entries
                // remain visible under category filters until pruned.
                storage
                    .clipboard_counts()
                    .map_or(storage.clipboard_limit(), |(total, _)| total)
                    .max(storage.clipboard_limit())
            };
            storage
                .search_clipboard_summaries(&search_term, limit)
                .unwrap_or_default()
        };

        let now = now_epoch_secs();
        let mut results = Vec::new();
        for entry in entries {
            if ctx.is_cancelled() {
                break;
            }
            let kind = classify_clipboard_entry(&entry);
            if active_filter != ClipboardFilter::All && kind != active_filter {
                continue;
            }
            results.push(entry_to_result(entry, results.len(), now, self.id(), kind));
            if results.len() >= MAX_RESULTS {
                break;
            }
        }
        results
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        let clip_id: i64 = item_id
            .strip_prefix("clip:")
            .ok_or_else(|| anyhow!("Invalid clipboard item id: {item_id}"))?
            .parse()?;

        match action_id {
            "" | "paste" => {
                let entry = load_entry_and_maybe_bump(&env.storage, clip_id)?;
                if entry.kind == "image" {
                    let path = entry
                        .image_path
                        .ok_or_else(|| anyhow!("Missing clipboard image path"))?;
                    Ok(ExecOutcome::PasteImage(PathBuf::from(path)))
                } else if entry.kind == "files" {
                    let paths = parse_file_paths(&entry);
                    if paths.is_empty() {
                        return Err(anyhow!("Clipboard entry has no file paths"));
                    }
                    Ok(ExecOutcome::PasteFiles(paths))
                } else {
                    let text = entry.text_content.unwrap_or(entry.preview_text);
                    Ok(ExecOutcome::PasteText(text))
                }
            }
            "paste_trimmed" => {
                let entry = load_entry_and_maybe_bump(&env.storage, clip_id)?;
                let text = entry.text_content.unwrap_or(entry.preview_text);
                let trimmed = collapse_whitespace(&text);
                Ok(ExecOutcome::PasteText(trimmed))
            }
            "smart_paste" => {
                let entry = load_entry(&env.storage, clip_id)?;
                let text = entry.text_content.unwrap_or(entry.preview_text);
                Ok(ExecOutcome::SwitchModeWithQuery(ViewMode::SmartPaste, text))
            }
            "copy" => {
                let entry = load_entry(&env.storage, clip_id)?;
                if entry.kind == "image" {
                    let path = entry
                        .image_path
                        .as_deref()
                        .ok_or_else(|| anyhow!("Missing clipboard image path"))?;
                    copy_image_to_clipboard(Path::new(path), true)?;
                } else if entry.kind == "files" {
                    let paths = parse_file_paths(&entry);
                    if paths.is_empty() {
                        return Err(anyhow!("Clipboard entry has no file paths"));
                    }
                    copy_files_to_clipboard(&paths, true)?;
                } else {
                    let text = entry.text_content.unwrap_or(entry.preview_text);
                    copy_text_to_clipboard(&text, true)?;
                }
                Ok(ExecOutcome::Toast("Copied to clipboard".into()))
            }
            "open_link" => {
                let entry = load_entry(&env.storage, clip_id)?;
                let raw = entry
                    .text_content
                    .as_deref()
                    .unwrap_or(entry.preview_text.as_str())
                    .trim();
                if raw.is_empty() {
                    return Err(anyhow!("Clipboard link is empty"));
                }
                let url = if raw.get(..4).is_some_and(|h| h.eq_ignore_ascii_case("www.")) {
                    format!("https://{raw}")
                } else {
                    raw.to_string()
                };
                open_on_monitor(&url, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "open_image" => {
                let entry = load_entry(&env.storage, clip_id)?;
                let path = entry
                    .image_path
                    .as_deref()
                    .ok_or_else(|| anyhow!("Missing clipboard image path"))?;
                open_on_monitor(path, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "copy_hex" | "copy_rgb" | "copy_hsl" => {
                let entry = load_entry(&env.storage, clip_id)?;
                let body = entry
                    .text_content
                    .as_deref()
                    .unwrap_or(entry.preview_text.as_str())
                    .trim();
                let (r, g, b) = parse_color(body)
                    .ok_or_else(|| anyhow!("Clipboard entry is not a valid color"))?;
                let formatted = match action_id {
                    "copy_hex" => format!("#{r:02X}{g:02X}{b:02X}"),
                    "copy_rgb" => format!("rgb({r}, {g}, {b})"),
                    _ => {
                        let (h, s, l) = rgb_to_hsl(r, g, b);
                        format!("hsl({h}, {s}%, {l}%)")
                    }
                };
                copy_text_to_clipboard(&formatted, true)?;
                Ok(ExecOutcome::Toast(format!("Copied {formatted}")))
            }
            "pin" => {
                let guard = env
                    .storage
                    .lock()
                    .map_err(|_| anyhow!("storage poisoned"))?;
                let _ = guard.toggle_clipboard_pin(clip_id)?;
                Ok(ExecOutcome::RefreshResults)
            }
            "delete" => {
                let removed = {
                    let guard = env
                        .storage
                        .lock()
                        .map_err(|_| anyhow!("storage poisoned"))?;
                    guard.delete_clipboard(clip_id)?
                };
                if let Some(path) = removed
                    && let Err(err) = std::fs::remove_file(&path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("Failed to remove clipboard image {path}: {err}");
                }
                Ok(ExecOutcome::RefreshResults)
            }
            "clear_unpinned" => Ok(ExecOutcome::ConfirmClearClipboard),
            other => Err(anyhow!("Unknown clipboard action: {other}")),
        }
    }
}

fn load_entry(storage: &Arc<Mutex<Storage>>, clip_id: i64) -> Result<ClipboardEntry> {
    let guard = storage.lock().map_err(|_| anyhow!("storage poisoned"))?;
    guard
        .get_clipboard(clip_id)?
        .ok_or_else(|| anyhow!("Clipboard entry {clip_id} not found"))
}

fn load_entry_and_maybe_bump(
    storage: &Arc<Mutex<Storage>>,
    clip_id: i64,
) -> Result<ClipboardEntry> {
    let guard = storage.lock().map_err(|_| anyhow!("storage poisoned"))?;
    let entry = guard
        .get_clipboard(clip_id)?
        .ok_or_else(|| anyhow!("Clipboard entry {clip_id} not found"))?;
    if AppSettings::load(&guard).clipboard_bump_on_paste {
        let _ = guard.touch_clipboard_entry(clip_id);
    }
    Ok(entry)
}

fn parse_file_paths(entry: &ClipboardEntry) -> Vec<PathBuf> {
    entry
        .text_content
        .as_deref()
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn build_subtitle(pinned: bool, source_app: Option<&str>, summary: String, age: &str) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if pinned {
        parts.push("Pinned".into());
    }
    if let Some(app) = source_app.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(app.to_string());
    }
    parts.push(summary);
    parts.push(age.to_string());
    parts.join(" · ")
}

fn entry_to_result(
    entry: ClipboardEntry,
    idx: usize,
    now: i64,
    provider_id: &'static str,
    kind: ClipboardFilter,
) -> ResultItem {
    let age = format_relative_age(now - entry.last_copied_at);
    let (preview, icon, subtitle, badge) = if entry.kind == "image" {
        let img = entry
            .image_path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_default();
        (
            PreviewContent::ImagePath(img.clone()),
            if entry.image_path.is_some() {
                IconSource::PngPath(img)
            } else {
                IconSource::Symbol("image".into())
            },
            build_subtitle(
                entry.pinned,
                entry.source_app.as_deref(),
                "Image".into(),
                &age,
            ),
            if entry.pinned { "Pinned" } else { "Image" },
        )
    } else if entry.kind == "files" {
        let paths = parse_file_paths(&entry);
        let count = paths.len().max(1);
        let full = entry
            .text_content
            .as_deref()
            .unwrap_or(entry.preview_text.as_str());
        let summary = if count == 1 {
            "1 file".into()
        } else {
            format!("{count} files")
        };
        (
            PreviewContent::Text(truncate_preview(full)),
            IconSource::Symbol("files".into()),
            build_subtitle(entry.pinned, entry.source_app.as_deref(), summary, &age),
            if entry.pinned { "Pinned" } else { "Files" },
        )
    } else {
        let full = entry
            .text_content
            .as_deref()
            .unwrap_or(entry.preview_text.as_str());
        let chars = full.chars().count();
        let (sym, badge_txt) = if entry.pinned {
            ("pin", "Pinned")
        } else {
            match kind {
                ClipboardFilter::Colors => ("theme", "Color"),
                ClipboardFilter::Links => ("quicklinks", "Link"),
                _ => ("clipboard", "Text"),
            }
        };
        (
            PreviewContent::Text(truncate_preview(full)),
            IconSource::Symbol(sym.into()),
            build_subtitle(
                entry.pinned,
                entry.source_app.as_deref(),
                format!("{chars} chars"),
                &age,
            ),
            badge_txt,
        )
    };

    let pin_label = if entry.pinned { "Unpin" } else { "Pin" };
    let score = (if entry.pinned { 5_000 } else { 1_000 }) - (idx as i64);

    let mut actions = vec![
        ActionItem::new("paste", "Paste to Active App", "Enter"),
        ActionItem::new("copy", "Copy to Clipboard", "Ctrl+C"),
    ];
    match kind {
        ClipboardFilter::Links => {
            actions.push(ActionItem::new("open_link", "Open Link", "Ctrl+O"));
        }
        ClipboardFilter::Colors => {
            actions.push(ActionItem::new("copy_hex", "Copy HEX", ""));
            actions.push(ActionItem::new("copy_rgb", "Copy RGB", ""));
            actions.push(ActionItem::new("copy_hsl", "Copy HSL", ""));
        }
        ClipboardFilter::Images => {
            actions.push(ActionItem::new("open_image", "Open Image", "Ctrl+O"));
        }
        ClipboardFilter::Text => {
            actions.push(ActionItem::new(
                "smart_paste",
                "Smart Paste / Translate",
                "Ctrl+T",
            ));
            actions.push(ActionItem::new(
                "paste_trimmed",
                "Paste Plain",
                "Ctrl+Shift+V",
            ));
        }
        _ => {}
    }
    actions.push(ActionItem::new("pin", pin_label, "Ctrl+Shift+P"));
    actions.push(ActionItem::new("delete", "Delete Entry", "Del"));
    actions.push(ActionItem::destructive(
        "clear_unpinned",
        "Clear Unpinned History",
        "Ctrl+Shift+Del",
    ));

    ResultItem {
        id: format!("clip:{}", entry.id),
        provider_id,
        title: entry.preview_text,
        subtitle,
        badge: badge.into(),
        icon,
        score,
        preview,
        actions,
        keywords: Vec::new(),
    }
}

fn truncate_preview(text: &str) -> String {
    text.chars().take(MAX_PREVIEW_CHARS).collect()
}

fn format_relative_age(delta_secs: i64) -> String {
    let secs = delta_secs.max(0);
    if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() < prefix.len() || !text.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = text.split_at(prefix.len());
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::*;
    use crate::core::types::SearchPrefs;

    fn mk_ctx(query: &str, filter: ClipboardFilter) -> QueryContext {
        let prefs = SearchPrefs {
            clipboard_filter: filter,
            ..Default::default()
        };
        QueryContext {
            raw_query: query.into(),
            query: query.into(),
            mode: ViewMode::Clipboard,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs,
        }
    }

    #[test]
    fn files_source_app_filter_and_smart_actions() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let (text_id, files_id) = {
            let guard = storage.lock().unwrap();
            let (t_id, _) = guard
                .upsert_clipboard_text_with_source("  hello\n\tworld  ", Some("Code"), 100)
                .unwrap();
            let (f_id, _) = guard
                .upsert_clipboard_files_with_source(
                    "files_hash_1",
                    &[
                        PathBuf::from(r"C:\tmp\a.txt"),
                        PathBuf::from(r"C:\tmp\b.txt"),
                    ],
                    Some("Explorer"),
                    100,
                )
                .unwrap();
            (t_id, f_id)
        };

        let provider = ClipboardProvider::new(Arc::clone(&storage));

        let file_items = provider.query(&mk_ctx("", ClipboardFilter::Files));
        assert_eq!(file_items.len(), 1);
        assert_eq!(file_items[0].id, format!("clip:{files_id}"));
        assert_eq!(file_items[0].badge, "Files");
        assert_eq!(file_items[0].icon, IconSource::Symbol("files".into()));
        assert!(file_items[0].subtitle.contains("Explorer"));
        assert!(file_items[0].subtitle.contains("2 files"));

        let code_items = provider.query(&mk_ctx("code", ClipboardFilter::All));
        assert_eq!(code_items.len(), 1);
        assert_eq!(code_items[0].id, format!("clip:{text_id}"));
        assert!(code_items[0].subtitle.contains("Code"));

        let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
        let out = provider
            .execute(&format!("clip:{files_id}"), "paste", &env)
            .unwrap();
        match out {
            ExecOutcome::PasteFiles(paths) => {
                assert_eq!(
                    paths,
                    vec![
                        PathBuf::from(r"C:\tmp\a.txt"),
                        PathBuf::from(r"C:\tmp\b.txt")
                    ]
                );
            }
            other => panic!("expected PasteFiles, got {other:?}"),
        }

        let out = provider
            .execute(&format!("clip:{text_id}"), "paste_trimmed", &env)
            .unwrap();
        match out {
            ExecOutcome::PasteText(txt) => assert_eq!(txt, "hello world"),
            other => panic!("expected PasteText, got {other:?}"),
        }

        let out = provider
            .execute(&format!("clip:{text_id}"), "clear_unpinned", &env)
            .unwrap();
        assert!(matches!(out, ExecOutcome::ConfirmClearClipboard));
        assert_eq!(storage.lock().unwrap().list_clipboard(10).unwrap().len(), 2);
    }

    #[test]
    fn paste_respects_clipboard_bump_on_paste_setting() {
        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let old_id = {
            let guard = storage.lock().unwrap();
            let (id, _) = guard.upsert_clipboard_text_at("old item", 100).unwrap();
            let settings = AppSettings {
                clipboard_bump_on_paste: false,
                ..Default::default()
            };
            settings.save(&guard).unwrap();
            id
        };

        let provider = ClipboardProvider::new(Arc::clone(&storage));
        let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());

        let _ = provider
            .execute(&format!("clip:{old_id}"), "paste", &env)
            .unwrap();
        assert_eq!(
            storage
                .lock()
                .unwrap()
                .get_clipboard(old_id)
                .unwrap()
                .unwrap()
                .last_copied_at,
            100
        );

        {
            let guard = storage.lock().unwrap();
            let settings = AppSettings {
                clipboard_bump_on_paste: true,
                ..Default::default()
            };
            settings.save(&guard).unwrap();
        }
        let _ = provider
            .execute(&format!("clip:{old_id}"), "paste", &env)
            .unwrap();
        assert!(
            storage
                .lock()
                .unwrap()
                .get_clipboard(old_id)
                .unwrap()
                .unwrap()
                .last_copied_at
                > 100
        );
    }

    #[test]
    fn filters_find_oldest_retained_matches_beyond_250_and_pins() {
        let mut storage = Storage::open_in_memory().unwrap();
        let limit = 255;
        storage.set_clipboard_limit(limit).unwrap();
        let (pin, _) = storage.upsert_clipboard_text("pinned").unwrap();
        storage.toggle_clipboard_pin(pin).unwrap();
        let (image, _) = storage
            .upsert_clipboard_image("img", "img.png", "image")
            .unwrap();
        let (color, _) = storage.upsert_clipboard_text("#abcdef").unwrap();
        let (link, _) = storage
            .upsert_clipboard_text("https://example.org")
            .unwrap();
        let (files, _) = storage
            .upsert_clipboard_files_with_source("files", &[PathBuf::from(r"C:\file")], None, limit)
            .unwrap();
        for i in 0..limit - 4 {
            storage
                .upsert_clipboard_text(&format!("example {i}"))
                .unwrap();
        }
        let provider = ClipboardProvider::new(Arc::new(Mutex::new(storage)));
        for (filter, query, expected) in [
            (ClipboardFilter::Images, "", image),
            (ClipboardFilter::Colors, "", color),
            (ClipboardFilter::Links, "example", link),
            (ClipboardFilter::Files, "", files),
        ] {
            let items = provider.query(&mk_ctx(query, filter));
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].id, format!("clip:{expected}"));
        }
        assert_eq!(
            provider.query(&mk_ctx("", ClipboardFilter::All)).len(),
            MAX_RESULTS
        );
    }

    #[test]
    fn unpinned_image_remains_visible_in_filtered_clipboard_until_pruned() {
        let mut storage = Storage::open_in_memory().unwrap();
        let limit = 50;
        storage.set_clipboard_limit(limit).unwrap();
        let (image, _) = storage
            .upsert_clipboard_image("img-pin", "img.png", "image")
            .unwrap();
        storage.toggle_clipboard_pin(image).unwrap();
        for i in 0..limit {
            storage
                .upsert_clipboard_text(&format!("text entry {i}"))
                .unwrap();
        }
        assert!(!storage.toggle_clipboard_pin(image).unwrap());
        let provider = ClipboardProvider::new(Arc::new(Mutex::new(storage)));
        let items = provider.query(&mk_ctx("", ClipboardFilter::Images));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, format!("clip:{image}"));
    }
}
