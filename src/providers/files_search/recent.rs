use super::builder::{file_hit_to_result, folder_actions};
use super::{FilesSearchProvider, shorten_home_path};
use crate::core::types::{FileFilter, IconSource, PreviewContent, ResultItem};
use crate::indexer::arena::FileHit;
use directories::UserDirs;
use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
const MAX_RECENT_FILES: usize = 20;

const RECENT_CACHE_TTL: Duration = Duration::from_secs(5);
const RECENT_SCAN_PER_FOLDER: usize = 120;

#[derive(Debug, Clone)]
pub(super) struct RecentEntry {
    modified: SystemTime,
    path: PathBuf,
    is_dir: bool,
    ext_lower: Option<String>,
}

impl FilesSearchProvider {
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

    pub(super) fn build_files_empty_state<F>(
        &self,
        filter: FileFilter,
        is_cancelled: F,
    ) -> Vec<ResultItem>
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
                    let path_str = dir.to_string_lossy().into_owned();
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
                path: entry.path.to_string_lossy().into_owned(),
                is_dir: entry.is_dir,
                score: 0,
            };
            items.push(file_hit_to_result(hit, idx + 10, false));
        }
        items
    }
}
