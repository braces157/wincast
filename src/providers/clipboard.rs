use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};

use crate::core::storage::{ClipboardEntry, Storage, now_epoch_secs};
use crate::core::types::{
    ActionItem, ClipboardFilter, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext,
    ResultItem, ViewMode,
};
use crate::inspector::classify_clipboard_entry;
use crate::platform::paste::{copy_image_to_clipboard, copy_text_to_clipboard};
use crate::providers::Provider;

const MAX_RESULTS: usize = 50;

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

        let entries = match self.storage.lock() {
            Ok(guard) => guard.list_clipboard(500).unwrap_or_default(),
            Err(_) => return Vec::new(),
        };

        let active_filter = if matches!(ctx.mode, ViewMode::Clipboard) {
            ctx.prefs.clipboard_filter
        } else {
            ClipboardFilter::All
        };
        let now = now_epoch_secs();
        let mut results = Vec::new();
        for (idx, entry) in entries.into_iter().enumerate() {
            if ctx.is_cancelled() {
                break;
            }
            if active_filter != ClipboardFilter::All && classify_clipboard_entry(&entry) != active_filter {
                continue;
            }
            if !search_term.is_empty() && !matches_clipboard(&entry, &search_term) {
                continue;
            }
            results.push(entry_to_result(entry, idx, now, self.id()));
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
                let entry = load_entry(&env.storage, clip_id)?;
                if entry.kind == "image" {
                    let path = entry
                        .image_path
                        .ok_or_else(|| anyhow!("Missing clipboard image path"))?;
                    Ok(ExecOutcome::PasteImage(PathBuf::from(path)))
                } else {
                    let text = entry.text_content.unwrap_or(entry.preview_text);
                    Ok(ExecOutcome::PasteText(text))
                }
            }
            "copy" => {
                let entry = load_entry(&env.storage, clip_id)?;
                if entry.kind == "image" {
                    let path = entry
                        .image_path
                        .as_deref()
                        .ok_or_else(|| anyhow!("Missing clipboard image path"))?;
                    copy_image_to_clipboard(Path::new(path), true)?;
                } else {
                    let text = entry.text_content.unwrap_or(entry.preview_text);
                    copy_text_to_clipboard(&text, true)?;
                }
                Ok(ExecOutcome::Toast("Copied to clipboard".into()))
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
                if let Some(path) = removed {
                    let _ = std::fs::remove_file(path);
                }
                Ok(ExecOutcome::RefreshResults)
            }
            "clear_unpinned" => {
                let removed = {
                    let guard = env
                        .storage
                        .lock()
                        .map_err(|_| anyhow!("storage poisoned"))?;
                    guard.clear_unpinned_clipboard()?
                };
                for path in removed {
                    let _ = std::fs::remove_file(path);
                }
                Ok(ExecOutcome::RefreshResults)
            }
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

fn matches_clipboard(entry: &ClipboardEntry, query: &str) -> bool {
    if entry.preview_text.to_lowercase().contains(query) {
        return true;
    }
    if let Some(text) = &entry.text_content {
        return text.to_lowercase().contains(query);
    }
    false
}

fn entry_to_result(
    entry: ClipboardEntry,
    idx: usize,
    now: i64,
    provider_id: &'static str,
) -> ResultItem {
    let age = format_relative_age(now - entry.last_copied_at);
    let is_image = entry.kind == "image";
    let (preview, icon, subtitle, badge) = if is_image {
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
            format!(
                "{}Image · {age}",
                if entry.pinned { "Pinned · " } else { "" }
            ),
            if entry.pinned { "Pinned" } else { "Image" },
        )
    } else {
        let full = entry
            .text_content
            .clone()
            .unwrap_or_else(|| entry.preview_text.clone());
        let kind = classify_clipboard_entry(&entry);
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
            PreviewContent::Text(full),
            IconSource::Symbol(sym.into()),
            format!(
                "{}{chars} chars · {age}",
                if entry.pinned { "Pinned · " } else { "" }
            ),
            badge_txt,
        )
    };

    let pin_label = if entry.pinned { "Unpin" } else { "Pin" };
    let score = (if entry.pinned { 5_000 } else { 1_000 }) - (idx as i64);

    ResultItem {
        id: format!("clip:{}", entry.id),
        provider_id,
        title: entry.preview_text,
        subtitle,
        badge: badge.into(),
        icon,
        score,
        preview,
        actions: vec![
            ActionItem::new("paste", "Paste to Active App", "Enter"),
            ActionItem::new("copy", "Copy to Clipboard", "Ctrl+C"),
            ActionItem::new("pin", pin_label, "Ctrl+Shift+P"),
            ActionItem::new("delete", "Delete Entry", "Del"),
            ActionItem::destructive("clear_unpinned", "Clear Unpinned History", "Ctrl+Shift+Del"),
        ],
        keywords: Vec::new(),
    }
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
