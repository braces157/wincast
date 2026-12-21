mod builder;
mod preview;
mod recent;
mod search;
mod shell;
#[cfg(test)]
mod tests;

use crate::core::types::{ExecEnv, ExecOutcome, QueryContext, ResultItem, ViewMode};
use crate::indexer::FileIndexManager;
use crate::indexer::service::launch_elevated_service_action;
use crate::platform::launch::open_on_monitor;
use crate::providers::Provider;
use anyhow::{Result, anyhow};
pub use preview::{resolve_file_preview, shorten_home_path};
use recent::RecentEntry;
pub(crate) use shell::reveal_path_in_explorer;
use shell::{move_to_recycle_bin, open_terminal_in_dir};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub struct FilesSearchProvider {
    index: Arc<FileIndexManager>,
    recent_cache: Mutex<Option<(Instant, Vec<RecentEntry>)>>,
}

impl FilesSearchProvider {
    pub fn new(index: Arc<FileIndexManager>) -> Self {
        Self {
            index,
            recent_cache: Mutex::new(None),
        }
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
                reveal_path_in_explorer(path, env.target_monitor)?;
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
