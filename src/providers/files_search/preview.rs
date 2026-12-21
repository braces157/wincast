use crate::core::types::{PreviewContent, PreviewMetaRow};
use directories::UserDirs;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
const MAX_PREVIEW_BYTES: usize = 4096;
const MAX_PREVIEW_LINES: usize = 18;

const TEXT_CODE_EXTS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "py", "md", "toml", "json", "yaml", "yml", "txt", "slint",
    "css", "scss", "html", "xml", "sql", "sh", "ps1", "bat", "cmd", "ini", "cfg", "log", "c",
    "cpp", "h", "hpp", "go", "java", "cs", "rb", "php", "lua", "zig", "csv",
];

pub fn shorten_home_path(path: &str) -> String {
    if let Some(user_dirs) = UserDirs::new() {
        let home = user_dirs.home_dir().to_string_lossy();
        let home_trim = home.trim_end_matches('\\');
        if !home_trim.is_empty()
            && let Some(prefix) = path.get(..home_trim.len())
            && prefix.eq_ignore_ascii_case(home_trim)
        {
            let rest = &path[home_trim.len()..];
            if rest.is_empty() {
                return "~".to_string();
            }
            if rest.starts_with('\\') || rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

pub fn resolve_file_preview(item_id: &str) -> PreviewContent {
    let Some(path_str) = item_id.strip_prefix("file:") else {
        return PreviewContent::None;
    };
    let path = Path::new(path_str);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| path_str.to_string());
    let parent = path
        .parent()
        .map(|p| shorten_home_path(&p.to_string_lossy()))
        .unwrap_or_else(|| shorten_home_path(path_str));
    let meta_fs = std::fs::metadata(path).ok();
    let is_dir = meta_fs
        .as_ref()
        .map(|m| m.is_dir())
        .unwrap_or_else(|| path.is_dir());
    let ext_lower = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    let kind = describe_kind(is_dir, ext_lower.as_deref());
    let mut meta = vec![
        PreviewMetaRow::new("Name", name.clone()),
        PreviewMetaRow::new("Where", parent),
        PreviewMetaRow::new("Kind", kind),
    ];
    if let Some(m) = meta_fs {
        if !is_dir {
            meta.push(PreviewMetaRow::new("Size", format_bytes(m.len())));
        }
        if let Ok(mod_t) = m.modified()
            && let Some(date) = format_system_time(mod_t)
        {
            meta.push(PreviewMetaRow::new("Modified", date));
        }
        if let Ok(cre_t) = m.created()
            && let Some(date) = format_system_time(cre_t)
        {
            meta.push(PreviewMetaRow::new("Created", date));
        }
    }

    let (image_path, text, is_code) = if !is_dir && ext_lower.as_deref() == Some("png") {
        (Some(PathBuf::from(path_str)), String::new(), false)
    } else if !is_dir
        && ext_lower
            .as_deref()
            .is_some_and(|e| TEXT_CODE_EXTS.contains(&e))
    {
        match read_text_snippet(path) {
            Some(snippet) => (None, snippet, true),
            None => (None, String::new(), false),
        }
    } else {
        (None, String::new(), false)
    };

    PreviewContent::Rich {
        title: name,
        text,
        is_code,
        image_path,
        meta,
    }
}

fn describe_kind(is_dir: bool, ext_lower: Option<&str>) -> String {
    if is_dir {
        return "Folder".into();
    }
    match ext_lower {
        Some("rs") => "Rust Source (.rs)".into(),
        Some("ts" | "tsx") => "TypeScript Source".into(),
        Some("js" | "jsx") => "JavaScript Source".into(),
        Some("py") => "Python Script (.py)".into(),
        Some("md") => "Markdown Document".into(),
        Some("pdf") => "PDF Document".into(),
        Some("png") => "PNG Image".into(),
        Some("jpg" | "jpeg") => "JPEG Image".into(),
        Some("webp") => "WebP Image".into(),
        Some("json") => "JSON File".into(),
        Some("toml") => "TOML Config".into(),
        Some("zip" | "7z" | "rar") => "Archive".into(),
        Some(ext) if !ext.is_empty() => format!("{} File", ext.to_ascii_uppercase()),
        _ => "File".into(),
    }
}

fn read_text_snippet(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; MAX_PREVIEW_BYTES];
    let n = file.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let slice = &buf[..n];
    if slice.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(slice);
    let lines: Vec<&str> = text.lines().take(MAX_PREVIEW_LINES).collect();
    Some(lines.join("\n"))
}

fn format_system_time(t: SystemTime) -> Option<String> {
    let secs = t.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(format_utc_date(secs))
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}

fn format_utc_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}
