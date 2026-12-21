use crate::core::types::{ClipboardEntry, ClipboardFilter};
use crate::providers::utilities::parse_color;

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
