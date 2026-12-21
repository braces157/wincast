mod identity;
mod presentation;
mod snapshot;
mod terminate;
mod win32;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};

use crate::core::types::{ExecEnv, ExecOutcome, QueryContext, ResultItem, ViewMode};
use crate::providers::Provider;
use crate::providers::files_search::reveal_path_in_explorer;

pub use identity::{
    ProcessInfo, ProcessTarget, format_app_item_id, format_single_pid_item_id, hash_exe_path,
    is_critical_process, parse_process_item_id,
};
pub use presentation::{build_process_results, format_memory_bytes};
pub use snapshot::{
    ProcessGroup, collect_multi_root_tree_pids, collect_process_tree_pids, group_processes,
    order_parents_first,
};
pub use win32::{enumerate_running_processes, try_enumerate_running_processes};

use identity::matches_app_group;
use terminate::{kill_app_group_and_trees, kill_single_pid_or_tree};
use win32::{query_process_image, try_enumerate_running_processes_with_cancel};

const PROCESS_CACHE_TTL: Duration = Duration::from_millis(2000);

pub struct KillProcessProvider {
    cache: Mutex<Option<(Instant, Vec<ProcessInfo>)>>,
}

impl KillProcessProvider {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(None),
        }
    }

    fn invalidate_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    fn cached_processes<F>(&self, is_cancelled: F) -> Vec<ProcessInfo>
    where
        F: Fn() -> bool,
    {
        if is_cancelled() {
            return Vec::new();
        }
        if let Ok(guard) = self.cache.lock()
            && let Some((cached_at, processes)) = guard.as_ref()
            && cached_at.elapsed() < PROCESS_CACHE_TTL
        {
            return processes.clone();
        }

        let processes = match try_enumerate_running_processes_with_cancel(&is_cancelled) {
            Ok(processes) if !is_cancelled() => processes,
            _ => return Vec::new(),
        };
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some((Instant::now(), processes.clone()));
        }
        processes
    }
}

impl Default for KillProcessProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for KillProcessProvider {
    fn id(&self) -> &'static str {
        "kill_process"
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::KillProcess)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if !self.supports_mode(&ctx.mode) || ctx.is_cancelled() {
            return Vec::new();
        }
        let processes = self.cached_processes(|| ctx.is_cancelled());
        build_process_results(self.id(), &processes, &ctx.query, || ctx.is_cancelled())
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        if matches!(
            action_id,
            "" | "kill" | "kill_all" | "kill_tree" | "kill_single" | "refresh"
        ) {
            self.invalidate_cache();
        }
        let target = parse_process_item_id(item_id)?;
        let (pid, creation_time, exe_hash, name, is_app_group) = match &target {
            ProcessTarget::App {
                primary_pid,
                primary_creation_time,
                exe_hash,
                name,
            } => (
                *primary_pid,
                *primary_creation_time,
                exe_hash.as_deref(),
                name.as_str(),
                true,
            ),
            ProcessTarget::SinglePid {
                pid,
                creation_time,
                name,
            } => (*pid, *creation_time, None, name.as_str(), false),
        };

        match action_id {
            "" | "kill" | "kill_all" => {
                // A pathless app row represents just the selected PID and its verified tree.
                let grouped = if is_app_group {
                    exe_hash.is_some()
                } else {
                    action_id == "kill_all"
                };
                let outcome = if grouped {
                    kill_app_group_and_trees(pid, creation_time, name, exe_hash)
                } else {
                    kill_single_pid_or_tree(pid, creation_time, name, true)
                };
                self.invalidate_cache();
                outcome
            }
            "kill_tree" => {
                let outcome = kill_single_pid_or_tree(pid, creation_time, name, true);
                self.invalidate_cache();
                outcome
            }
            "kill_single" => {
                let outcome = kill_single_pid_or_tree(pid, creation_time, name, false);
                self.invalidate_cache();
                outcome
            }
            "copy_pid" => Ok(ExecOutcome::CopyAndToast {
                text: pid.to_string(),
                toast: format!("Copied PID {pid}"),
            }),
            "reveal" => {
                let exe = query_process_image(pid)
                    .or_else(|| {
                        enumerate_running_processes()
                            .into_iter()
                            .find(|p| matches_app_group(p, name, exe_hash) && p.exe_path.is_some())
                            .and_then(|p| p.exe_path)
                    })
                    .ok_or_else(|| anyhow!("Executable path unavailable for {name} (PID {pid})"))?;
                reveal_path_in_explorer(Path::new(&exe), env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "refresh" => Ok(ExecOutcome::RefreshResults),
            other => Err(anyhow!("Unknown kill-process action: {other}")),
        }
    }
}
