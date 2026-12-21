use super::shorten_home_path;
use crate::core::types::{ActionItem, IconSource, PreviewContent, ResultItem};
use crate::indexer::arena::FileHit;
use std::path::Path;

pub(super) fn file_hit_to_result(hit: FileHit, idx: usize, is_root_inline: bool) -> ResultItem {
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

pub(super) fn folder_actions(is_root_inline: bool) -> Vec<ActionItem> {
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
