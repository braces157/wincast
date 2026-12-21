use std::cmp::Reverse;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use directories::UserDirs;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, ILCreateFromPathW, ILFree,
    SHFILEOPSTRUCTW, SHFileOperationW, SHOpenFolderAndSelectItems,
};
use windows::core::PCWSTR;

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, FileFilter, IconSource, PreviewContent, PreviewMetaRow,
    QueryContext, ResultItem, ViewMode,
};
use crate::indexer::FileIndexManager;
use crate::indexer::arena::FileHit;
use crate::indexer::service::launch_elevated_service_action;
use crate::platform::launch::{
    LaunchOptions, find_executable_on_path, follow_external_launch_onto_monitor, open_on_monitor,
    shell_execute_on_monitor, snapshot_before_external_launch,
};
use crate::providers::Provider;

const MAX_RESULTS: usize = 50;
const MAX_PREVIEW_BYTES: usize = 4096;
const MAX_PREVIEW_LINES: usize = 18;
const MAX_RECENT_FILES: usize = 20;
const MAX_FILTERED_FETCH: usize = MAX_RESULTS * 30;
const RECENT_CACHE_TTL: Duration = Duration::from_secs(5);
const RECENT_SCAN_PER_FOLDER: usize = 120;

const TEXT_CODE_EXTS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "py", "md", "toml", "json", "yaml", "yml", "txt", "slint",
    "css", "scss", "html", "xml", "sql", "sh", "ps1", "bat", "cmd", "ini", "cfg", "log", "c",
    "cpp", "h", "hpp", "go", "java", "cs", "rb", "php", "lua", "zig", "csv",
];

pub struct FilesSearchProvider {
    index: Arc<FileIndexManager>,
    recent_cache: Mutex<Option<(Instant, Vec<RecentEntry>)>>,
}

#[derive(Debug, Clone)]
struct RecentEntry {
    modified: SystemTime,
    path: PathBuf,
    is_dir: bool,
    ext_lower: Option<String>,
}

impl FilesSearchProvider {
    pub fn new(index: Arc<FileIndexManager>) -> Self {
        Self {
            index,
            recent_cache: Mutex::new(None),
        }
    }

    pub fn index_handle(&self) -> Arc<FileIndexManager> {
        Arc::clone(&self.index)
    }

    pub fn resolve_preview(&self, item_id: &str) -> PreviewContent {
        resolve_file_preview(item_id)
    }
}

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

impl Provider for FilesSearchProvider {
    fn id(&self) -> &'static str {
        "files"
    }

    fn prefix(&self) -> Option<&'static str> {
        Some("f ")
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root | ViewMode::Files)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if ctx.is_cancelled() {
            return Vec::new();
        }
        match ctx.mode {
            ViewMode::Root => self.query_root_inline(ctx),
            ViewMode::Files => self.query_files_mode(ctx),
            _ => Vec::new(),
        }
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        match item_id {
            "files:status" | "files:action:rebuild" => {
                self.index.trigger_rebuild();
                return Ok(ExecOutcome::Toast("Rebuilding native file index…".into()));
            }
            "files:action:enable_ntfs" => {
                launch_elevated_service_action(true)?;
                let _ = self.index.probe_service_now();
                return Ok(ExecOutcome::Toast(
                    "Requested UAC to install Instant Whole-Disk NTFS Service".into(),
                ));
            }
            "files:action:disable_ntfs" => {
                launch_elevated_service_action(false)?;
                let _ = self.index.probe_service_now();
                return Ok(ExecOutcome::Toast(
                    "Requested UAC to uninstall NTFS Index Service".into(),
                ));
            }
            _ => {}
        }

        let path_str = item_id.strip_prefix("file:").unwrap_or(item_id);
        let path = Path::new(path_str);
        match action_id {
            "" | "open" => {
                open_on_monitor(path_str, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "browse" => Ok(ExecOutcome::SetFolderScope(Some(PathBuf::from(path_str)))),
            "show_in_files" => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(path_str)
                    .to_string();
                Ok(ExecOutcome::SwitchModeWithQuery(ViewMode::Files, name))
            }
            "reveal" => {
                reveal_in_explorer(path, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "copy_file" => {
                crate::platform::paste::copy_file_to_clipboard(path)?;
                Ok(ExecOutcome::Toast("Copied file to clipboard".into()))
            }
            "copy_path" => {
                crate::platform::paste::copy_text_to_clipboard(path_str, false)?;
                Ok(ExecOutcome::Toast("Copied path to clipboard".into()))
            }
            "open_terminal" => {
                let dir = if path.is_dir() {
                    path
                } else {
                    path.parent().unwrap_or(path)
                };
                open_terminal_in_dir(dir, env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "trash" => {
                move_to_recycle_bin(path)?;
                Ok(ExecOutcome::Toast("Moved to Recycle Bin".into()))
            }
            other => Err(anyhow!("unknown file action: {other}")),
        }
    }
}

impl FilesSearchProvider {
    fn query_root_inline(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !ctx.prefs.root_include_files || ctx.prefs.root_max_files == 0 {
            return Vec::new();
        }
        let term = ctx.query.trim();
        if term.chars().count() < 2 {
            return Vec::new();
        }
        let fetch = ctx.prefs.root_max_files.saturating_mul(2).clamp(8, 20);
        let (hits, _) = self.index.search(term, fetch, || ctx.is_cancelled());
        if ctx.is_cancelled() {
            return Vec::new();
        }
        hits.into_iter()
            .take(ctx.prefs.root_max_files)
            .enumerate()
            .map(|(i, h)| file_hit_to_result(h, i, true))
            .collect()
    }

    fn query_files_mode(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        let term = ctx.query.trim();
        let filter = ctx.prefs.file_filter;
        let scope = ctx.prefs.folder_scope.as_deref();

        if term.is_empty() {
            return if let Some(dir) = scope {
                list_directory_items(dir, filter, || ctx.is_cancelled())
            } else {
                self.build_files_empty_state(filter, || ctx.is_cancelled())
            };
        }

        let scope_lower = scope.map(|s| normalize_dir_prefix(&s.to_string_lossy()));
        let scoped = index_query(term, scope_lower.as_deref(), filter);
        let limit = if filter == FileFilter::All && scope.is_none() {
            MAX_RESULTS
        } else {
            MAX_FILTERED_FETCH
        };
        let (mut hits, _) = self.index.search(&scoped, limit, || ctx.is_cancelled());
        if ctx.is_cancelled() {
            return Vec::new();
        }
        // Path terms disable fuzzy matching in the native index. Keep the old
        // bounded fallback for misspellings, and verify scope on every result.
        if hits.is_empty() && scope.is_some() {
            let unscoped = index_query(term, None, filter);
            (hits, _) = self
                .index
                .search(&unscoped, MAX_FILTERED_FETCH, || ctx.is_cancelled());
        }
        if ctx.is_cancelled() {
            return Vec::new();
        }
        hits.into_iter()
            .filter(|h| matches_scope_and_filter(h, scope_lower.as_deref(), filter))
            .take(MAX_RESULTS)
            .enumerate()
            .map(|(i, h)| file_hit_to_result(h, i, false))
            .collect()
    }

    fn recent_entries<F>(&self, is_cancelled: &F) -> Vec<RecentEntry>
    where
        F: Fn() -> bool,
    {
        if is_cancelled() {
            return Vec::new();
        }
        if let Ok(guard) = self.recent_cache.lock()
            && let Some((cached_at, entries)) = guard.as_ref()
            && cached_at.elapsed() < RECENT_CACHE_TTL
        {
            return entries.clone();
        }

        let Some(user_dirs) = UserDirs::new() else {
            return Vec::new();
        };
        let folders = [
            user_dirs.desktop_dir(),
            user_dirs.download_dir(),
            user_dirs.document_dir(),
        ];
        let mut recent = Vec::new();
        for maybe_dir in folders.into_iter().flatten() {
            if is_cancelled() {
                return Vec::new();
            }
            let Ok(entries) = std::fs::read_dir(maybe_dir) else {
                continue;
            };
            for entry in entries.flatten().take(RECENT_SCAN_PER_FOLDER) {
                if is_cancelled() {
                    return Vec::new();
                }
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let ext_lower = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase());
                recent.push(RecentEntry {
                    modified: meta.modified().unwrap_or(UNIX_EPOCH),
                    path,
                    is_dir: meta.is_dir(),
                    ext_lower,
                });
            }
        }
        recent.sort_by_key(|entry| Reverse(entry.modified));
        if is_cancelled() {
            return Vec::new();
        }
        if let Ok(mut guard) = self.recent_cache.lock() {
            *guard = Some((Instant::now(), recent.clone()));
        }
        recent
    }

    fn build_files_empty_state<F>(&self, filter: FileFilter, is_cancelled: F) -> Vec<ResultItem>
    where
        F: Fn() -> bool,
    {
        if is_cancelled() {
            return Vec::new();
        }
        let mut items = Vec::new();
        let Some(user_dirs) = UserDirs::new() else {
            return items;
        };

        let quick_folders: [(&str, Option<&Path>); 4] = [
            ("Desktop", user_dirs.desktop_dir()),
            ("Downloads", user_dirs.download_dir()),
            ("Documents", user_dirs.document_dir()),
            ("Home", Some(user_dirs.home_dir())),
        ];

        if filter == FileFilter::All || filter == FileFilter::Folders {
            for (idx, (label, maybe_dir)) in quick_folders.iter().enumerate() {
                if is_cancelled() {
                    return Vec::new();
                }
                if let Some(dir) = maybe_dir
                    && dir.is_dir()
                {
                    let path_str = dir.to_string_lossy().to_string();
                    items.push(ResultItem {
                        id: format!("file:{path_str}"),
                        provider_id: "files",
                        title: (*label).to_string(),
                        subtitle: shorten_home_path(&path_str),
                        badge: "Folder".into(),
                        icon: IconSource::ShellPath(path_str),
                        score: 1_500 - (idx as i64 * 10),
                        preview: PreviewContent::None,
                        actions: folder_actions(false),
                        keywords: vec![label.to_lowercase(), "folder".into()],
                    });
                }
            }
        }

        let recent = self.recent_entries(&is_cancelled);
        if is_cancelled() {
            return Vec::new();
        }
        for (idx, entry) in recent
            .into_iter()
            .filter(|entry| filter.matches(entry.is_dir, entry.ext_lower.as_deref()))
            .take(MAX_RECENT_FILES)
            .enumerate()
        {
            let name = entry
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let hit = FileHit {
                name,
                path: entry.path.to_string_lossy().to_string(),
                is_dir: entry.is_dir,
                score: 0,
            };
            items.push(file_hit_to_result(hit, idx + 10, false));
        }
        items
    }
}

// Push constraints into the index before ranking. The NTFS service caps
// responses at 200 hits regardless of the requested limit.
fn index_query<'a>(
    term: &'a str,
    scope: Option<&str>,
    filter: FileFilter,
) -> std::borrow::Cow<'a, str> {
    if scope.is_none() && filter == FileFilter::All {
        return term.into();
    }
    let mut query = String::new();
    if let Some(prefix) = scope {
        query.push_str(&format!(r#"path:"{prefix}" "#));
    }
    let extensions = match filter {
        FileFilter::All => "",
        FileFilter::Folders => {
            query.push_str("folder: ");
            ""
        }
        FileFilter::Documents => "pdf;doc;docx;xls;xlsx;ppt;pptx;txt;md;rtf;odt;csv;epub",
        FileFilter::Images => "png;jpg;jpeg;webp;gif;bmp;svg;ico;tif;tiff;heic;avif",
        FileFilter::Code => {
            "rs;ts;tsx;js;jsx;py;go;java;c;cpp;h;hpp;cs;rb;php;swift;kt;sh;ps1;bat;cmd;toml;json;yaml;yml;xml;html;css;scss;sql;slint;lua;zig"
        }
        FileFilter::Archives => "zip;7z;rar;tar;gz;bz2;xz;zst;tgz;iso",
    };
    if !extensions.is_empty() {
        // Multiple ext: terms are a union. Preserve explicit extensions and
        // apply the category predicate to those results after searching.
        let parsed = crate::indexer::query::ParsedQuery::parse(term);
        if parsed.extensions.is_empty() {
            query.push_str("ext:");
            query.push_str(extensions);
            query.push(' ');
        }
    }
    query.push_str(term);
    query.into()
}

fn matches_scope_and_filter(hit: &FileHit, scope_lower: Option<&str>, filter: FileFilter) -> bool {
    if let Some(prefix) = scope_lower {
        let p_low = hit.path.to_lowercase();
        if !p_low.starts_with(prefix) {
            return false;
        }
    }
    let ext = Path::new(&hit.name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    filter.matches(hit.is_dir, ext.as_deref())
}

fn normalize_dir_prefix(dir: &str) -> String {
    let mut s = dir.trim().replace('/', "\\").to_lowercase();
    if !s.ends_with('\\') {
        s.push('\\');
    }
    s
}

fn list_directory_items<F>(dir: &Path, filter: FileFilter, is_cancelled: F) -> Vec<ResultItem>
where
    F: Fn() -> bool,
{
    if is_cancelled() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut rows: Vec<(bool, String, String, PathBuf)> = Vec::with_capacity(MAX_RESULTS + 1);
    for entry in entries.flatten() {
        if is_cancelled() {
            return Vec::new();
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        if !filter.matches(is_dir, ext.as_deref()) {
            continue;
        }
        rows.push((is_dir, name.to_lowercase(), name.to_string(), path));
        if rows.len() > MAX_RESULTS {
            rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            rows.truncate(MAX_RESULTS);
        }
    }
    if is_cancelled() {
        return Vec::new();
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter()
        .take(MAX_RESULTS)
        .enumerate()
        .map(|(i, (is_dir, _, name, path))| {
            file_hit_to_result(
                FileHit {
                    name,
                    path: path.to_string_lossy().to_string(),
                    is_dir,
                    score: 0,
                },
                i,
                false,
            )
        })
        .collect()
}

fn file_hit_to_result(hit: FileHit, idx: usize, is_root_inline: bool) -> ResultItem {
    let parent = Path::new(&hit.path)
        .parent()
        .map(|p| shorten_home_path(&p.to_string_lossy()))
        .unwrap_or_else(|| shorten_home_path(&hit.path));
    let badge = if hit.is_dir {
        "Folder".to_string()
    } else {
        Path::new(&hit.name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.len() <= 6)
            .map(|e| e.to_ascii_uppercase())
            .unwrap_or_else(|| "File".to_string())
    };
    let score = if is_root_inline {
        400 - (idx as i64 * 15)
    } else {
        2_000 - (idx as i64 * 10)
    };
    let actions = if hit.is_dir {
        folder_actions(is_root_inline)
    } else {
        file_actions(is_root_inline)
    };

    ResultItem {
        id: format!("file:{}", hit.path),
        provider_id: "files",
        title: hit.name,
        subtitle: parent,
        badge,
        icon: IconSource::ShellPath(hit.path),
        score,
        preview: PreviewContent::None,
        actions,
        keywords: Vec::new(),
    }
}

fn file_actions(is_root_inline: bool) -> Vec<ActionItem> {
    let mut actions = vec![ActionItem::new("open", "Open", "Enter")];
    if is_root_inline {
        actions.push(ActionItem::new(
            "show_in_files",
            "Show in Search Files",
            "Ctrl+Shift+F",
        ));
    }
    actions.extend([
        ActionItem::new("reveal", "Reveal in File Explorer", "Ctrl+Shift+R"),
        ActionItem::new("copy_path", "Copy Path", "Ctrl+Shift+C"),
        ActionItem::new("copy_file", "Copy File", "Ctrl+C"),
        ActionItem::new("open_terminal", "Open in Terminal", "Ctrl+T"),
        ActionItem::destructive("trash", "Move to Recycle Bin", "Del"),
    ]);
    actions
}

fn folder_actions(is_root_inline: bool) -> Vec<ActionItem> {
    let mut actions = vec![
        ActionItem::new("open", "Open in Explorer", "Enter"),
        ActionItem::new("browse", "Browse Folder", "Tab"),
    ];
    if is_root_inline {
        actions.push(ActionItem::new(
            "show_in_files",
            "Show in Search Files",
            "Ctrl+Shift+F",
        ));
    }
    actions.extend([
        ActionItem::new("reveal", "Reveal in File Explorer", "Ctrl+Shift+R"),
        ActionItem::new("copy_path", "Copy Path", "Ctrl+Shift+C"),
        ActionItem::new("open_terminal", "Open in Terminal", "Ctrl+T"),
        ActionItem::destructive("trash", "Move to Recycle Bin", "Del"),
    ]);
    actions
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

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn reveal_in_explorer(path: &Path, target_monitor: isize) -> Result<()> {
    let before = snapshot_before_external_launch(target_monitor);
    let wide = to_wide_null(&path.to_string_lossy());
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let pidl = unsafe { ILCreateFromPathW(PCWSTR(wide.as_ptr())) };
    let ok = !pidl.is_null() && {
        let r = unsafe { SHOpenFolderAndSelectItems(pidl, None, 0) }.is_ok();
        unsafe { ILFree(Some(pidl as *const _)) };
        r
    };
    if hr.is_ok() {
        unsafe { CoUninitialize() };
    }
    if ok {
        follow_external_launch_onto_monitor(target_monitor, before);
        return Ok(());
    }
    let arg = format!("/select,\"{}\"", path.display());
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: "explorer.exe",
        args: Some(&arg),
        dir: None,
        target_monitor,
        follow_new_window: true,
    })
}

fn open_terminal_in_dir(dir: &Path, target_monitor: isize) -> Result<()> {
    let dir_str = dir.to_string_lossy().to_string();
    if let Some(wt_path) = find_executable_on_path("wt.exe") {
        let wt_str = wt_path.to_string_lossy().to_string();
        let wt_args = format!("-d \"{dir_str}\"");
        if shell_execute_on_monitor(LaunchOptions {
            verb: "open",
            file: &wt_str,
            args: Some(&wt_args),
            dir: Some(&dir_str),
            target_monitor,
            follow_new_window: true,
        })
        .is_ok()
        {
            return Ok(());
        }
    }
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: "cmd.exe",
        args: None,
        dir: Some(&dir_str),
        target_monitor,
        follow_new_window: true,
    })
    .with_context(|| format!("failed to launch terminal in {dir_str}"))
}

fn move_to_recycle_bin(path: &Path) -> Result<()> {
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain([0, 0])
        .collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0) as u16,
        ..Default::default()
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    check_trash_result(path, rc, op.fAnyOperationsAborted.as_bool())
}

fn check_trash_result(path: &Path, rc: i32, aborted: bool) -> Result<()> {
    if aborted {
        return Err(anyhow!(
            "Move to Recycle Bin cancelled for {}",
            path.display()
        ));
    }
    if rc != 0 {
        return Err(anyhow!("SHFileOperationW failed with code {rc}"))
            .with_context(|| format!("trash {}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    use crate::core::types::SearchPrefs;

    #[test]
    fn shorten_home_path_handles_non_ascii_without_panicking() {
        for path in [r"C:\Users\日本語\Documents\report.txt", r"C:\Users\日本語"] {
            assert!(!shorten_home_path(path).is_empty());
        }

        if let Some(user_dirs) = UserDirs::new() {
            let home = user_dirs.home_dir().to_string_lossy();
            let home_trim = home.trim_end_matches('\\');
            if !home_trim.is_empty() {
                let boundary_path = format!("{}日\\file.txt", "a".repeat(home_trim.len() - 1));
                assert_eq!(shorten_home_path(&boundary_path), boundary_path.as_str());
            }
        }
    }

    #[test]
    fn provider_queries_native_index_filters_scopes_and_resolves_lazy_preview() {
        let base = std::env::temp_dir().join(format!("wincast_fsprov_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("tree");
        let src_dir = root.join("src");
        let docs_dir = root.join("docs");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&docs_dir).unwrap();
        std::fs::write(
            src_dir.join("engine.rs"),
            "pub fn run() {\n    println!(\"ok\");\n}\n",
        )
        .unwrap();
        std::fs::write(docs_dir.join("engine.md"), "# Engine docs").unwrap();

        let mgr = Arc::new(FileIndexManager::start_for_roots(
            base.join("idx.bin"),
            vec![root.clone()],
        ));
        let provider = FilesSearchProvider::new(Arc::clone(&mgr));

        let ctx = QueryContext {
            raw_query: "engine".into(),
            query: "engine".into(),
            mode: ViewMode::Files,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: SearchPrefs {
                file_filter: FileFilter::Code,
                folder_scope: Some(src_dir.clone()),
                ..SearchPrefs::default()
            },
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut results = Vec::new();
        while Instant::now() < deadline {
            results = provider.query(&ctx);
            if results.iter().any(|r| r.title == "engine.rs") {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }

        assert!(
            results
                .iter()
                .any(|r| r.title == "engine.rs" && r.badge == "RS")
        );
        assert!(!results.iter().any(|r| r.title == "engine.md"));
        assert_eq!(results[0].preview, PreviewContent::None);

        // Lazy preview produces Rich code preview + structured metadata
        let preview = provider.resolve_preview(&results[0].id);
        match preview {
            PreviewContent::Rich {
                title,
                text,
                is_code,
                meta,
                ..
            } => {
                assert_eq!(title, "engine.rs");
                assert!(is_code);
                assert!(text.contains("pub fn run()"));
                assert!(
                    meta.iter()
                        .any(|m| m.label == "Name" && m.value == "engine.rs")
                );
                assert!(meta.iter().any(|m| m.label == "Size"));
            }
            other => panic!("expected Rich preview, got {other:?}"),
        }

        // Root inline files respect root_include_files and never attach previews
        let root_ctx = QueryContext {
            raw_query: "engine".into(),
            query: "engine".into(),
            mode: ViewMode::Root,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: SearchPrefs::default(),
        };
        let root_hits = provider.query(&root_ctx);
        assert!(root_hits.iter().any(|r| r.title == "engine.rs"));
        assert!(root_hits.iter().all(|r| r.preview == PreviewContent::None));

        let root_disabled = QueryContext {
            prefs: SearchPrefs {
                root_include_files: false,
                ..SearchPrefs::default()
            },
            ..root_ctx
        };
        assert!(provider.query(&root_disabled).is_empty());

        // Files empty state has no index maintenance rows
        let home_ctx = QueryContext {
            raw_query: String::new(),
            query: String::new(),
            mode: ViewMode::Files,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: SearchPrefs::default(),
        };
        let home = provider.query(&home_ctx);
        assert!(!home.iter().any(|r| r.id == "files:action:rebuild"));
        assert!(!home.iter().any(|r| r.id == "files:action:enable_ntfs"));

        mgr.shutdown();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scope_is_case_insensitive_and_excludes_sibling_prefixes() {
        let prefix = normalize_dir_prefix(r"C:\Docs");
        let matches = |path: &str| {
            matches_scope_and_filter(
                &FileHit {
                    name: "one.txt".into(),
                    path: path.into(),
                    is_dir: false,
                    score: 0,
                },
                Some(&prefix),
                FileFilter::All,
            )
        };
        assert!(matches(r"c:\DOCS\sub\one.txt"));
        assert!(!matches(r"C:\DocsOld\one.txt"));
    }

    #[test]
    fn directory_listing_is_cancellable_bounded_and_folders_first() {
        let dir = std::env::temp_dir().join(format!(
            "wincast_listing_{}",
            crate::providers::utilities::generate_uuid_v4()
        ));
        std::fs::create_dir(&dir).unwrap();
        for i in 0..=MAX_RESULTS {
            std::fs::write(dir.join(format!("a{i:02}.txt")), b"a\0b").unwrap();
        }
        std::fs::create_dir(dir.join("z")).unwrap();
        let checks = std::cell::Cell::new(0);
        assert!(
            list_directory_items(&dir, FileFilter::All, || {
                checks.set(checks.get() + 1);
                checks.get() == 3
            })
            .is_empty()
        );
        assert_eq!(checks.get(), 3);
        let items = list_directory_items(&dir, FileFilter::All, || false);
        assert_eq!(items.len(), MAX_RESULTS);
        assert_eq!(items[0].title, "z");
        assert_eq!(items[1].title, "a00.txt");
        assert_eq!(
            items.last().unwrap().title,
            format!("a{:02}.txt", MAX_RESULTS - 2)
        );
        assert!(matches!(resolve_file_preview(&items[1].id),
            PreviewContent::Rich { text, is_code: false, .. } if text.is_empty()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn aborted_shell_operation_is_not_a_successful_trash() {
        let path = Path::new("example.txt");
        assert!(check_trash_result(path, 0, false).is_ok());
        assert!(
            check_trash_result(path, 0, true)
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        assert!(check_trash_result(path, 5, false).is_err());
    }

    #[test]
    fn index_constraints_apply_before_the_candidate_limit() {
        use crate::indexer::query::{KindFilter, ParsedQuery};
        let scope = normalize_dir_prefix("C:/My Docs");
        let query = index_query("main", Some(&scope), FileFilter::Code);
        let parsed = ParsedQuery::parse(&query);
        assert!(parsed.matches_path(r"c:\my docs\src\main.rs"));
        assert!(!parsed.matches_path(r"c:\my docs old\main.rs"));
        assert!(parsed.extensions.iter().any(|(_, ext)| ext == "rs"));
        assert!(!parsed.extensions.iter().any(|(_, ext)| ext == "jpg"));
        let explicit = index_query("ext:ts main", None, FileFilter::Code);
        assert_eq!(explicit, "ext:ts main");
        let folders = index_query("main", None, FileFilter::Folders);
        assert_eq!(ParsedQuery::parse(&folders).kind, KindFilter::FoldersOnly);
    }
}
