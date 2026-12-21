use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME,
    GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, IsProcessCritical, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, PreviewMetaRow, QueryContext,
    ResultItem, ViewMode,
};
use crate::platform::launch::{LaunchOptions, shell_execute_on_monitor};
use crate::providers::Provider;

/// Critical Windows kernel and session processes that must never be offered for termination.
const CRITICAL_PROCESSES: &[&str] = &[
    "system",
    "idle",
    "registry",
    "memory compression",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "svchost.exe",
    "lsass.exe",
    "winlogon.exe",
    "fontdrvhost.exe",
    "dwm.exe",
];

const PROCESS_CACHE_TTL: Duration = Duration::from_millis(2000);
const MAX_PROCESS_IMAGE_PATH_CHARS: usize = 32_768;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub creation_time: Option<u64>,
    pub memory_bytes: u64,
    pub threads: u32,
    pub instance_count: usize,
    pub window_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessGroup {
    pub name: String,
    pub primary_pid: u32,
    pub primary_creation_time: Option<u64>,
    pub parent_pid: u32,
    pub exe_path: Option<String>,
    pub exe_hash: Option<String>,
    pub total_memory_bytes: u64,
    pub total_threads: u32,
    pub process_count: usize,
    pub has_external_children: bool,
    pub window_title: Option<String>,
    pub all_window_titles: Vec<String>,
    pub pids: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessTarget {
    /// Grouped application entry scoped by executable identity (`exe_hash` when available).
    App {
        primary_pid: u32,
        primary_creation_time: Option<u64>,
        exe_hash: Option<String>,
        name: String,
    },
    /// Specific single PID validated by `creation_time` before termination.
    SinglePid {
        pid: u32,
        creation_time: Option<u64>,
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminateOutcome {
    Terminated,
    AlreadyExited,
    PendingExit,
    IdentityMismatch,
    AccessDenied,
}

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
                reveal_in_explorer(Path::new(&exe), env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "refresh" => Ok(ExecOutcome::RefreshResults),
            other => Err(anyhow!("Unknown kill-process action: {other}")),
        }
    }
}

/// Terminates all instances matching `(name, exe_hash)` plus their verified non-critical
/// descendant trees. Kills root/supervisor processes first so multi-process apps (Chromium,
/// Electron, Spotify) cannot respawn crashed children, then runs a mop-up sweep that also
/// catches late-spawned descendants whose parent already exited.
fn kill_app_group_and_trees(
    pid: u32,
    creation_time: Option<u64>,
    name: &str,
    expected_hash: Option<&str>,
) -> Result<ExecOutcome> {
    kill_group_with(
        pid,
        creation_time,
        name,
        expected_hash,
        try_enumerate_running_processes,
        terminate_pid,
    )
}

fn kill_group_with(
    pid: u32,
    creation_time: Option<u64>,
    name: &str,
    expected_hash: Option<&str>,
    mut enumerate: impl FnMut() -> Result<Vec<ProcessInfo>>,
    mut terminate: impl FnMut(u32, Option<u64>, u32) -> TerminateOutcome,
) -> Result<ExecOutcome> {
    if is_protected_pid_or_name(pid, name) {
        return Ok(ExecOutcome::Toast(format!(
            "Refused to kill protected process {name}"
        )));
    }
    let Some(expected_ct) = creation_time else {
        return Ok(ExecOutcome::Toast(format!(
            "Cannot verify {name} (PID {pid}) identity; refresh process list"
        )));
    };
    let self_pid = current_pid();
    let snapshot = enumerate().context("Failed to enumerate running processes")?;
    // Numeric Kill All resolves the path here, in the same snapshot used for targeting.
    let primary_hash = snapshot
        .iter()
        .find(|p| {
            p.pid == pid
                && p.creation_time == Some(expected_ct)
                && p.name.eq_ignore_ascii_case(name)
        })
        .and_then(ProcessInfo::verified_exe_hash)
        .filter(|hash| expected_hash.is_none_or(|expected| hash == expected));
    let Some(primary_hash) = primary_hash else {
        return Ok(ExecOutcome::RefreshAndToast(format!(
            "{name} changed or could not be verified before termination; list refreshed"
        )));
    };
    let exe_hash = Some(primary_hash.as_str());
    let seed_pids: Vec<u32> = snapshot
        .iter()
        .filter(|p| p.pid != self_pid && matches_app_group(p, name, exe_hash))
        .map(|p| p.pid)
        .collect();

    let target_pids = collect_multi_root_tree_pids(&snapshot, &seed_pids, self_pid);
    let ordered = order_parents_first(&snapshot, &target_pids);

    let mut targeted_identities: HashMap<u32, Option<u64>> = HashMap::new();
    for p in &snapshot {
        if target_pids.contains(&p.pid) {
            targeted_identities.insert(p.pid, p.creation_time);
        }
    }

    let mut confirmed_exited = 0usize;
    let mut pending_exit = 0usize;
    let mut denied_pids: HashSet<u32> = HashSet::new();

    for (idx, &target_pid) in ordered.iter().enumerate() {
        let expected_ct = targeted_identities.get(&target_pid).copied().flatten();
        let wait_ms = if idx < 3 { 150 } else { 40 };
        match terminate(target_pid, expected_ct, wait_ms) {
            TerminateOutcome::Terminated | TerminateOutcome::AlreadyExited => {
                confirmed_exited += 1;
            }
            TerminateOutcome::PendingExit => {
                pending_exit += 1;
            }
            TerminateOutcome::IdentityMismatch => {}
            TerminateOutcome::AccessDenied => {
                denied_pids.insert(target_pid);
            }
        }
    }

    // Brief settle + mop-up pass for any straggler matching the app group OR late-spawned
    // descendant whose original parent already exited during pass 1.
    std::thread::sleep(Duration::from_millis(80));
    if let Ok(follow_up) = enumerate() {
        let explorer_pids: HashSet<u32> = snapshot
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case("explorer.exe"))
            .map(|p| p.pid)
            .collect();
        let straggler_seeds: Vec<u32> = collect_followup_seeds(
            &follow_up,
            name,
            exe_hash,
            &targeted_identities,
            &denied_pids,
            self_pid,
        )
        .into_iter()
        .filter(|pid| {
            !follow_up
                .iter()
                .any(|p| p.pid == *pid && explorer_pids.contains(&p.parent_pid))
        })
        .collect();
        if !straggler_seeds.is_empty() {
            let extra = collect_multi_root_tree_pids(&follow_up, &straggler_seeds, self_pid);
            let follow_ct: HashMap<u32, Option<u64>> =
                follow_up.iter().map(|p| (p.pid, p.creation_time)).collect();
            for &pid in &order_parents_first(&follow_up, &extra) {
                if denied_pids.contains(&pid) {
                    continue;
                }
                let Some(ct) = follow_ct.get(&pid).copied().flatten() else {
                    continue;
                };
                targeted_identities.insert(pid, Some(ct));
                match terminate(pid, Some(ct), 100) {
                    TerminateOutcome::Terminated | TerminateOutcome::AlreadyExited => {
                        confirmed_exited += 1;
                    }
                    TerminateOutcome::PendingExit => {
                        pending_exit += 1;
                    }
                    TerminateOutcome::IdentityMismatch => {}
                    TerminateOutcome::AccessDenied => {
                        denied_pids.insert(pid);
                    }
                }
            }
        }
    }

    let total_targeted = targeted_identities.len();
    let final_snap = match enumerate() {
        Ok(s) => s,
        Err(_) => {
            if confirmed_exited == 0 && pending_exit == 0 {
                return Ok(ExecOutcome::Toast(format!(
                    "Cannot kill {name}: access denied and final state could not be verified"
                )));
            }
            return Ok(ExecOutcome::RefreshAndToast(format!(
                "Terminated {confirmed_exited} process(es) of {name} (could not verify remaining state)"
            )));
        }
    };

    let surviving =
        count_surviving_targets(&final_snap, name, exe_hash, &targeted_identities, self_pid);

    if surviving == 0 {
        if total_targeted == 1 {
            Ok(ExecOutcome::RefreshAndToast(format!("Killed {name}")))
        } else {
            Ok(ExecOutcome::RefreshAndToast(format!(
                "Killed {name} ({total_targeted} processes)"
            )))
        }
    } else if confirmed_exited == 0 && pending_exit == 0 {
        Ok(ExecOutcome::Toast(format!(
            "Cannot kill {name}: access denied (elevated/protected)"
        )))
    } else if denied_pids.is_empty() && pending_exit > 0 {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Termination sent to {name} ({surviving} still exiting)"
        )))
    } else {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Killed {name} ({surviving} surviving process(es))"
        )))
    }
}

fn kill_single_pid_or_tree(
    pid: u32,
    expected_creation_time: Option<u64>,
    expected_name: &str,
    include_tree: bool,
) -> Result<ExecOutcome> {
    if is_protected_pid_or_name(pid, expected_name) {
        return Ok(ExecOutcome::Toast(format!(
            "Refused to kill protected process {expected_name} (PID {pid})"
        )));
    }
    let Some(expected_ct) = expected_creation_time else {
        return Ok(ExecOutcome::Toast(format!(
            "Cannot verify {expected_name} (PID {pid}) identity; refresh process list"
        )));
    };
    let snapshot =
        try_enumerate_running_processes().context("Failed to enumerate running processes")?;
    let Some(live) = snapshot.iter().find(|p| p.pid == pid) else {
        return Ok(ExecOutcome::RefreshAndToast(format!(
            "{expected_name} (PID {pid}) already exited"
        )));
    };
    if !live.name.eq_ignore_ascii_case(expected_name) || live.creation_time != Some(expected_ct) {
        return Ok(ExecOutcome::RefreshAndToast(format!(
            "PID {pid} was reassigned to a new process ({}); list refreshed",
            live.name
        )));
    }

    let self_pid = current_pid();
    let targets = if include_tree {
        let tree = collect_process_tree_pids(&snapshot, pid, self_pid);
        order_parents_first(&snapshot, &tree)
    } else {
        vec![pid]
    };

    let ct_by_pid: HashMap<u32, Option<u64>> =
        snapshot.iter().map(|p| (p.pid, p.creation_time)).collect();
    let total = targets.len();
    let mut exited = 0usize;
    let mut pending = 0usize;
    let mut mismatched = 0usize;

    for (idx, &tpid) in targets.iter().enumerate() {
        let wait_ms = if idx == 0 { 250 } else { 50 };
        let ct = ct_by_pid.get(&tpid).copied().flatten();
        match terminate_pid(tpid, ct, wait_ms) {
            TerminateOutcome::Terminated | TerminateOutcome::AlreadyExited => exited += 1,
            TerminateOutcome::PendingExit => pending += 1,
            TerminateOutcome::IdentityMismatch => mismatched += 1,
            TerminateOutcome::AccessDenied => {}
        }
    }

    if total == 1 && mismatched == 1 {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "PID {pid} changed before termination; list refreshed"
        )))
    } else if exited == 0 && pending == 0 {
        Ok(ExecOutcome::Toast(format!(
            "Cannot kill {} (PID {pid}): access denied (elevated/protected)",
            live.name
        )))
    } else if total == 1 && pending == 1 {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Termination requested for {} (PID {pid}, still exiting)",
            live.name
        )))
    } else if total == 1 {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Killed {} (PID {pid})",
            live.name
        )))
    } else if exited == total {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Killed {} tree ({total} processes)",
            live.name
        )))
    } else if pending > 0 {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Killed {exited} of {total} in {} tree ({pending} still exiting)",
            live.name
        )))
    } else {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Killed {exited} of {total} processes in {} tree",
            live.name
        )))
    }
}

/// Finds straggler seeds in `follow_up`: either processes still matching `(name, exe_hash)` OR
/// late-spawned children whose parent was in `prior_targets` with a verified creation timestamp
/// (never matching a reused parent PID).
fn collect_followup_seeds(
    follow_up: &[ProcessInfo],
    name: &str,
    exe_hash: Option<&str>,
    prior_targets: &HashMap<u32, Option<u64>>,
    denied_pids: &HashSet<u32>,
    self_pid: u32,
) -> Vec<u32> {
    let live_by_pid: HashMap<u32, &ProcessInfo> = follow_up.iter().map(|p| (p.pid, p)).collect();
    let mut seeds = Vec::new();
    for p in follow_up {
        if p.pid == self_pid || denied_pids.contains(&p.pid) || is_critical_process(&p.name) {
            continue;
        }
        if matches_app_group(p, name, exe_hash) && p.creation_time.is_some() {
            seeds.push(p.pid);
            continue;
        }
        if !name.eq_ignore_ascii_case("explorer.exe")
            && let Some(Some(parent_ct)) = prior_targets.get(&p.parent_pid)
        {
            // Reject reused parent PIDs: if `parent_pid` is live now with a different creation
            // time, this child belongs to an unrelated newer process, not our exited parent.
            let parent_reused = live_by_pid
                .get(&p.parent_pid)
                .is_some_and(|lp| lp.creation_time != Some(*parent_ct));
            if !parent_reused
                && p.creation_time
                    .is_some_and(|child_ct| child_ct >= *parent_ct)
            {
                seeds.push(p.pid);
            }
        }
    }
    seeds
}

fn count_surviving_targets(
    final_snap: &[ProcessInfo],
    name: &str,
    exe_hash: Option<&str>,
    targeted_identities: &HashMap<u32, Option<u64>>,
    self_pid: u32,
) -> usize {
    final_snap
        .iter()
        .filter(|p| {
            if p.pid == self_pid || is_critical_process(&p.name) {
                return false;
            }
            if matches_app_group(p, name, exe_hash) {
                return true;
            }
            match targeted_identities.get(&p.pid) {
                Some(Some(expected_ct)) => p.creation_time == Some(*expected_ct),
                Some(None) => true,
                None => false,
            }
        })
        .count()
}

pub fn hash_exe_path(path: &str) -> String {
    let normalized = path.trim().to_ascii_lowercase();
    let digest = blake3::hash(normalized.as_bytes()).to_hex();
    digest[..12].to_string()
}

#[derive(PartialEq, Eq, Hash)]
enum GroupKey {
    Executable(String, String),
    Isolated(u32),
}

impl ProcessInfo {
    fn verified_exe_hash(&self) -> Option<String> {
        self.creation_time?;
        self.exe_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(hash_exe_path)
    }

    fn group_key(&self) -> GroupKey {
        match self.verified_exe_hash() {
            Some(hash) => GroupKey::Executable(self.name.to_ascii_lowercase(), hash),
            None => GroupKey::Isolated(self.pid),
        }
    }
}

fn matches_app_group(proc: &ProcessInfo, name: &str, exe_hash: Option<&str>) -> bool {
    proc.name.eq_ignore_ascii_case(name)
        && exe_hash.is_some_and(|hash| proc.verified_exe_hash().as_deref() == Some(hash))
}

/// Only a verified identity and a known image path permit grouping across PIDs.
pub fn group_processes(processes: &[ProcessInfo]) -> Vec<ProcessGroup> {
    let mut by_key: HashMap<GroupKey, Vec<&ProcessInfo>> = HashMap::new();
    for p in processes {
        by_key.entry(p.group_key()).or_default().push(p);
    }

    let mut groups = Vec::with_capacity(by_key.len());
    for (key, members) in by_key {
        let exe_hash = match key {
            GroupKey::Executable(_, hash) => Some(hash),
            GroupKey::Isolated(_) => None,
        };
        let member_pids: HashSet<u32> = members.iter().map(|p| p.pid).collect();
        let member_ct: HashMap<u32, u64> = members
            .iter()
            .filter_map(|p| p.creation_time.map(|ct| (p.pid, ct)))
            .collect();

        // Pick the best primary PID: prefer a root process (parent not in group) with a visible
        // window, then a root process with the highest memory, then highest memory overall.
        let Some(primary) = members.iter().copied().max_by_key(|p| {
            let is_root = !member_pids.contains(&p.parent_pid);
            let has_window = p.window_title.is_some();
            (is_root, has_window, p.memory_bytes)
        }) else {
            continue;
        };

        let has_external_children = processes.iter().any(|cand| {
            !member_pids.contains(&cand.pid)
                && !is_critical_process(&cand.name)
                && member_ct
                    .get(&cand.parent_pid)
                    .is_some_and(|&parent_ct| cand.creation_time.is_some_and(|ct| ct >= parent_ct))
        });

        let total_memory_bytes: u64 = members
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p.memory_bytes));
        let total_threads: u32 = members
            .iter()
            .fold(0u32, |acc, p| acc.saturating_add(p.threads));
        let exe_path = primary
            .exe_path
            .clone()
            .or_else(|| members.iter().find_map(|p| p.exe_path.clone()));

        let mut all_window_titles = Vec::new();
        for p in &members {
            if let Some(ref wt) = p.window_title
                && !all_window_titles.iter().any(|existing| existing == wt)
            {
                all_window_titles.push(wt.clone());
            }
        }
        let window_title = primary
            .window_title
            .clone()
            .or_else(|| all_window_titles.first().cloned());

        let mut pids: Vec<u32> = members.iter().map(|p| p.pid).collect();
        pids.sort_unstable();

        groups.push(ProcessGroup {
            name: primary.name.clone(),
            primary_pid: primary.pid,
            primary_creation_time: primary.creation_time,
            parent_pid: primary.parent_pid,
            exe_path,
            exe_hash,
            total_memory_bytes,
            total_threads,
            process_count: members.len(),
            has_external_children,
            window_title,
            all_window_titles,
            pids,
        });
    }

    groups.sort_by(|a, b| {
        b.total_memory_bytes
            .cmp(&a.total_memory_bytes)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.primary_pid.cmp(&b.primary_pid))
    });
    groups
}

pub fn build_process_results<F>(
    provider_id: &'static str,
    processes: &[ProcessInfo],
    raw_query: &str,
    is_cancelled: F,
) -> Vec<ResultItem>
where
    F: Fn() -> bool,
{
    let q = raw_query.trim().to_lowercase();
    let is_numeric_pid_query = !q.is_empty() && q.bytes().all(|b| b.is_ascii_digit());

    if is_numeric_pid_query {
        return build_single_pid_results(provider_id, processes, &q, is_cancelled);
    }

    let groups = group_processes(processes);
    let mut name_group_counts: HashMap<String, usize> = HashMap::new();
    for g in &groups {
        *name_group_counts
            .entry(g.name.to_ascii_lowercase())
            .or_insert(0) += 1;
    }

    let mut results = Vec::new();

    for group in groups {
        if is_cancelled() {
            break;
        }
        let name_lower = group.name.to_lowercase();
        let stem_lower = name_lower.strip_suffix(".exe").unwrap_or(&name_lower);
        let path_lower = group.exe_path.as_deref().map(str::to_lowercase);
        let win_match = group
            .all_window_titles
            .iter()
            .any(|w| w.to_lowercase().contains(&q));

        let ram_kib = (group.total_memory_bytes / 1024).min(100_000_000) as i64;
        let ram_tie = (group.total_memory_bytes / (1024 * 1024)).min(4_000) as i64;

        let score = if q.is_empty() {
            if ram_kib > 0 { 10 + ram_kib } else { 1 }
        } else if name_lower == q || stem_lower == q {
            20_000 + ram_tie
        } else if name_lower.starts_with(&q) {
            12_000 + ram_tie
        } else if name_lower.contains(&q) {
            6_000 + ram_tie
        } else if win_match {
            5_000 + ram_tie
        } else if path_lower.as_deref().is_some_and(|p| p.contains(&q)) {
            3_000 + ram_tie
        } else {
            continue;
        };

        let ram_label = format_memory_bytes(group.total_memory_bytes);
        let has_duplicate_basename = name_group_counts.get(&name_lower).copied().unwrap_or(0) > 1;
        let mut subtitle_parts = Vec::with_capacity(4);
        if has_duplicate_basename
            && let Some(folder) = group
                .exe_path
                .as_deref()
                .and_then(|p| Path::new(p).parent())
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().into_owned())
        {
            subtitle_parts.push(folder);
        }
        if let Some(ref wt) = group.window_title {
            subtitle_parts.push(truncate_title(wt, 42));
        }
        if group.process_count > 1 {
            subtitle_parts.push(format!("{} processes", group.process_count));
            subtitle_parts.push(format!("PID {}", group.primary_pid));
        } else {
            subtitle_parts.push(format!("PID {}", group.primary_pid));
            if group.window_title.is_none() {
                subtitle_parts.push(format!("{} threads", group.total_threads));
            }
        }

        let icon = group
            .exe_path
            .clone()
            .map(IconSource::ShellPath)
            .unwrap_or_else(|| IconSource::Symbol("kill".into()));

        let mut meta = vec![
            PreviewMetaRow::new("Memory", ram_label.clone()),
            PreviewMetaRow::new("Processes", group.process_count.to_string()),
            PreviewMetaRow::new("PID", group.primary_pid.to_string()),
            PreviewMetaRow::new("Threads", group.total_threads.to_string()),
            PreviewMetaRow::new("Parent PID", group.parent_pid.to_string()),
        ];
        if let Some(ref wt) = group.window_title {
            meta.push(PreviewMetaRow::new("Window", wt.clone()));
        }
        if let Some(ref exe) = group.exe_path {
            meta.push(PreviewMetaRow::new("Executable", exe.clone()));
        }

        let primary_label = if group.process_count > 1 {
            format!("Kill All {} ({})", group.name, group.process_count)
        } else if group.has_external_children {
            "Kill Process & Tree".to_string()
        } else {
            "Kill Process".to_string()
        };
        let mut actions = vec![ActionItem::destructive("kill", primary_label, "Enter")];
        if group.process_count > 1 || group.has_external_children {
            actions.push(ActionItem::destructive(
                "kill_single",
                format!("Kill Single PID ({})", group.primary_pid),
                "Ctrl+Shift+1",
            ));
        }
        actions.push(ActionItem::new("copy_pid", "Copy PID", "Ctrl+Shift+C"));
        if group.exe_path.is_some() {
            actions.push(ActionItem::new("reveal", "Reveal in Explorer", "Ctrl+E"));
        }
        actions.push(ActionItem::new("refresh", "Refresh Process List", "Ctrl+R"));

        let mut keywords = vec![
            group.primary_pid.to_string(),
            stem_lower.to_string(),
            "kill".into(),
            "process".into(),
        ];
        for wt in &group.all_window_titles {
            keywords.push(wt.to_lowercase());
        }
        if let Some(p) = path_lower {
            keywords.push(p);
        }

        results.push(ResultItem {
            id: format_app_item_id(
                group.primary_pid,
                group.primary_creation_time,
                group.exe_hash.as_deref(),
                &group.name,
            ),
            provider_id,
            title: group.name.clone(),
            subtitle: subtitle_parts.join(" · "),
            badge: ram_label,
            icon,
            score,
            preview: PreviewContent::Rich {
                title: group.name,
                text: group.window_title.unwrap_or_default(),
                is_code: false,
                image_path: None,
                meta,
            },
            actions,
            keywords,
        });
    }

    results
}

fn build_single_pid_results<F>(
    provider_id: &'static str,
    processes: &[ProcessInfo],
    q: &str,
    is_cancelled: F,
) -> Vec<ResultItem>
where
    F: Fn() -> bool,
{
    let mut results = Vec::new();
    for proc in processes {
        if is_cancelled() {
            break;
        }
        let pid_str = proc.pid.to_string();
        let ram_tie = (proc.memory_bytes / (1024 * 1024)).min(4_000) as i64;
        let score = if pid_str == q {
            25_000 + ram_tie
        } else if pid_str.starts_with(q) {
            10_000 + ram_tie
        } else {
            continue;
        };

        let ram_label = format_memory_bytes(proc.memory_bytes);
        let mut subtitle_parts = Vec::with_capacity(3);
        if let Some(ref wt) = proc.window_title {
            subtitle_parts.push(truncate_title(wt, 42));
        }
        subtitle_parts.push(format!("PID {}", proc.pid));
        if proc.instance_count > 1 {
            subtitle_parts.push(format!("{} instances", proc.instance_count));
        } else {
            subtitle_parts.push(format!("{} threads", proc.threads));
        }

        let icon = proc
            .exe_path
            .clone()
            .map(IconSource::ShellPath)
            .unwrap_or_else(|| IconSource::Symbol("kill".into()));

        let mut meta = vec![
            PreviewMetaRow::new("Memory", ram_label.clone()),
            PreviewMetaRow::new("PID", pid_str.clone()),
            PreviewMetaRow::new("Threads", proc.threads.to_string()),
            PreviewMetaRow::new("Parent PID", proc.parent_pid.to_string()),
            PreviewMetaRow::new("Processes", proc.instance_count.to_string()),
        ];
        if let Some(ref wt) = proc.window_title {
            meta.push(PreviewMetaRow::new("Window", wt.clone()));
        }
        if let Some(ref exe) = proc.exe_path {
            meta.push(PreviewMetaRow::new("Executable", exe.clone()));
        }

        let mut actions = vec![ActionItem::destructive(
            "kill",
            "Kill Process & Tree",
            "Enter",
        )];
        if proc.instance_count > 1 {
            actions.push(ActionItem::destructive(
                "kill_all",
                format!("Kill All {} ({})", proc.name, proc.instance_count),
                "Ctrl+Shift+K",
            ));
        }
        actions.push(ActionItem::destructive(
            "kill_single",
            format!("Kill Single PID ({})", proc.pid),
            "Ctrl+Shift+1",
        ));
        actions.push(ActionItem::new("copy_pid", "Copy PID", "Ctrl+Shift+C"));
        if proc.exe_path.is_some() {
            actions.push(ActionItem::new("reveal", "Reveal in Explorer", "Ctrl+E"));
        }
        actions.push(ActionItem::new("refresh", "Refresh Process List", "Ctrl+R"));

        results.push(ResultItem {
            id: format_single_pid_item_id(proc.pid, proc.creation_time, &proc.name),
            provider_id,
            title: proc.name.clone(),
            subtitle: subtitle_parts.join(" · "),
            badge: ram_label,
            icon,
            score,
            preview: PreviewContent::Rich {
                title: proc.name.clone(),
                text: proc.window_title.clone().unwrap_or_default(),
                is_code: false,
                image_path: None,
                meta,
            },
            actions,
            keywords: vec![pid_str, proc.name.to_lowercase()],
        });
    }
    results
}

pub fn format_app_item_id(
    primary_pid: u32,
    primary_creation_time: Option<u64>,
    exe_hash: Option<&str>,
    name: &str,
) -> String {
    let ct = primary_creation_time.unwrap_or(0);
    let hash = exe_hash.unwrap_or("");
    format!("proc_app:{primary_pid}:{ct}:{hash}:{name}")
}

pub fn format_single_pid_item_id(pid: u32, creation_time: Option<u64>, name: &str) -> String {
    let ct = creation_time.unwrap_or(0);
    format!("proc:{pid}:{ct}:{name}")
}

pub fn parse_process_item_id(id: &str) -> Result<ProcessTarget> {
    if let Some(rest) = id.strip_prefix("proc_app:") {
        let mut parts = rest.splitn(4, ':');
        let pid_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let ct_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let hash_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let name = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let primary_pid: u32 = pid_str
            .parse()
            .map_err(|_| anyhow!("Invalid PID in process item id: {id}"))?;
        let ct_raw: u64 = ct_str
            .parse()
            .map_err(|_| anyhow!("Invalid creation time in item id: {id}"))?;
        if name.is_empty() {
            return Err(anyhow!("Missing process name in id: {id}"));
        }
        return Ok(ProcessTarget::App {
            primary_pid,
            primary_creation_time: (ct_raw != 0).then_some(ct_raw),
            exe_hash: (!hash_str.is_empty()).then(|| hash_str.to_string()),
            name: name.to_string(),
        });
    }
    if let Some(rest) = id.strip_prefix("proc:") {
        let mut parts = rest.splitn(3, ':');
        let pid_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let ct_str = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let name = parts
            .next()
            .ok_or_else(|| anyhow!("Malformed process item id: {id}"))?;
        let pid: u32 = pid_str
            .parse()
            .map_err(|_| anyhow!("Invalid PID in process item id: {id}"))?;
        let ct_raw: u64 = ct_str
            .parse()
            .map_err(|_| anyhow!("Invalid creation time in item id: {id}"))?;
        if name.is_empty() {
            return Err(anyhow!("Missing process name in id: {id}"));
        }
        return Ok(ProcessTarget::SinglePid {
            pid,
            creation_time: (ct_raw != 0).then_some(ct_raw),
            name: name.to_string(),
        });
    }
    Err(anyhow!("Invalid process item id: {id}"))
}

pub fn is_critical_process(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    CRITICAL_PROCESSES.contains(&lower.as_str())
}

fn is_protected_pid_or_name(pid: u32, name: &str) -> bool {
    pid == 0 || pid == 4 || pid == current_pid() || is_critical_process(name)
}

pub fn format_memory_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "—".into();
    }
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= 10.0 * MIB {
        format!("{:.0} MB", b / MIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else {
        format!("{:.0} KB", (b / KIB).max(1.0))
    }
}

/// Collects `root_pid` and all verified non-critical, non-self descendant PIDs in BFS order.
pub fn collect_process_tree_pids(
    snapshot: &[ProcessInfo],
    root_pid: u32,
    self_pid: u32,
) -> Vec<u32> {
    collect_multi_root_tree_pids(snapshot, &[root_pid], self_pid)
}

/// Collects `seed_pids` and all non-critical, non-self descendant PIDs whose parent-child edge
/// is verified by creation timestamp (`child.creation_time >= parent.creation_time`), preventing
/// stale `th32ParentProcessID` values after PID reuse from pulling in unrelated processes.
/// Descendants of `explorer.exe` are never traversed because shell-launched apps are unrelated.
pub fn collect_multi_root_tree_pids(
    snapshot: &[ProcessInfo],
    seed_pids: &[u32],
    self_pid: u32,
) -> Vec<u32> {
    let mut by_pid: HashMap<u32, &ProcessInfo> = HashMap::with_capacity(snapshot.len());
    let mut children_by_parent: HashMap<u32, Vec<&ProcessInfo>> = HashMap::new();
    for p in snapshot {
        by_pid.insert(p.pid, p);
        children_by_parent.entry(p.parent_pid).or_default().push(p);
    }

    let mut ordered = Vec::new();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    for &seed in seed_pids {
        if seed != 0 && seed != 4 && seed != self_pid && visited.insert(seed) {
            queue.push_back(seed);
        }
    }

    while let Some(pid) = queue.pop_front() {
        ordered.push(pid);
        let Some(parent) = by_pid.get(&pid) else {
            continue;
        };
        if parent.name.eq_ignore_ascii_case("explorer.exe") {
            continue;
        }
        let parent_ct = parent.creation_time;
        let Some(parent_ct) = parent_ct else {
            continue;
        };
        if let Some(kids) = children_by_parent.get(&pid) {
            for kid in kids {
                let valid_edge = kid
                    .creation_time
                    .is_some_and(|child_ct| child_ct >= parent_ct);
                if valid_edge
                    && kid.pid != self_pid
                    && kid.pid != 0
                    && kid.pid != 4
                    && !is_critical_process(&kid.name)
                    && visited.insert(kid.pid)
                {
                    queue.push_back(kid.pid);
                }
            }
        }
    }
    ordered
}

/// Orders `target_pids` from top-level roots down to deepest children so parent/supervisor
/// processes are terminated first and cannot respawn crashed child renderers.
pub fn order_parents_first(snapshot: &[ProcessInfo], target_pids: &[u32]) -> Vec<u32> {
    let target_set: HashSet<u32> = target_pids.iter().copied().collect();
    let by_pid: HashMap<u32, &ProcessInfo> = snapshot.iter().map(|p| (p.pid, p)).collect();

    let depth_of = |pid: u32| -> usize {
        let mut cur = pid;
        let mut depth = 0usize;
        let mut seen = HashSet::new();
        seen.insert(cur);
        while let Some(proc) = by_pid.get(&cur) {
            let ppid = proc.parent_pid;
            if !target_set.contains(&ppid) || !seen.insert(ppid) {
                break;
            }
            let valid_edge = match (
                by_pid.get(&ppid).and_then(|p| p.creation_time),
                proc.creation_time,
            ) {
                (Some(pt), Some(ct)) => ct >= pt,
                _ => false,
            };
            if !valid_edge {
                break;
            }
            depth += 1;
            cur = ppid;
        }
        depth
    };

    let mut out = target_pids.to_vec();
    out.sort_by_key(|&pid| (depth_of(pid), pid));
    out
}

fn current_pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

pub fn enumerate_running_processes() -> Vec<ProcessInfo> {
    let never_cancel = || false;
    try_enumerate_running_processes_with_cancel(&never_cancel).unwrap_or_default()
}

pub fn try_enumerate_running_processes() -> Result<Vec<ProcessInfo>> {
    let never_cancel = || false;
    try_enumerate_running_processes_with_cancel(&never_cancel)
}

fn try_enumerate_running_processes_with_cancel<F>(is_cancelled: &F) -> Result<Vec<ProcessInfo>>
where
    F: Fn() -> bool,
{
    if is_cancelled() {
        return Ok(Vec::new());
    }
    let self_pid = current_pid();
    let window_titles = collect_visible_window_titles();
    if is_cancelled() {
        return Ok(Vec::new());
    }

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .context("CreateToolhelp32Snapshot failed")?;
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(anyhow!(
            "CreateToolhelp32Snapshot returned INVALID_HANDLE_VALUE"
        ));
    }

    let mut raw = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let iter_result: Result<()> = (|| {
        // SAFETY: `snapshot` is a valid ToolHelp handle checked against INVALID_HANDLE_VALUE,
        // and `entry.dwSize` is initialized before each call.
        unsafe {
            if let Err(err) = Process32FirstW(snapshot, &mut entry) {
                if GetLastError() == ERROR_NO_MORE_FILES {
                    return Ok(());
                }
                return Err(anyhow!("Process32FirstW failed: {err}"));
            }
            loop {
                if is_cancelled() {
                    break;
                }
                let pid = entry.th32ProcessID;
                let name = decode_wide_z(&entry.szExeFile);
                if pid != 0
                    && pid != 4
                    && pid != self_pid
                    && !name.is_empty()
                    && !is_critical_process(&name)
                {
                    let (exe_path, memory_bytes, creation_time) = query_process_details(pid);
                    if is_cancelled() {
                        break;
                    }
                    raw.push(ProcessInfo {
                        pid,
                        parent_pid: entry.th32ParentProcessID,
                        name,
                        exe_path,
                        creation_time,
                        memory_bytes,
                        threads: entry.cntThreads,
                        instance_count: 1,
                        window_title: window_titles.get(&pid).map(|titles| titles.join(" · ")),
                    });
                }
                entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
                if let Err(err) = Process32NextW(snapshot, &mut entry) {
                    if GetLastError() == ERROR_NO_MORE_FILES {
                        break;
                    }
                    return Err(anyhow!("Process32NextW failed: {err}"));
                }
            }
        }
        Ok(())
    })();

    // SAFETY: `snapshot` was verified valid above and is closed exactly once.
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    iter_result?;
    if is_cancelled() {
        return Ok(Vec::new());
    }

    set_instance_counts(&mut raw);

    raw.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.pid.cmp(&b.pid))
    });
    Ok(raw)
}

fn set_instance_counts(processes: &mut [ProcessInfo]) {
    let mut counts = HashMap::new();
    for p in processes.iter() {
        *counts.entry(p.group_key()).or_insert(0) += 1;
    }
    for p in processes {
        p.instance_count = counts[&p.group_key()];
    }
}

fn query_process_details(pid: u32) -> (Option<String>, u64, Option<u64>) {
    let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return (None, 0, None),
    };
    let exe_path = query_image_from_handle(handle);
    let mem_bytes = query_working_set_from_handle(handle);
    let creation_time = query_creation_time_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    (exe_path, mem_bytes, creation_time)
}

fn query_process_image(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let path = query_image_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    path
}

fn query_image_from_handle(handle: HANDLE) -> Option<String> {
    let mut capacity = 512usize;
    loop {
        let mut buf = vec![0u16; capacity];
        let mut len = capacity as u32;
        // SAFETY: `handle` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION;
        // `buf` is valid for `len` UTF-16 code units and `len` receives the written length.
        let res = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        match res {
            Ok(()) if len > 0 => {
                return Some(String::from_utf16_lossy(
                    &buf[..(len as usize).min(capacity)],
                ));
            }
            Ok(()) => return None,
            Err(err)
                if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult()
                    && capacity < MAX_PROCESS_IMAGE_PATH_CHARS =>
            {
                let requested = len as usize;
                let next = capacity
                    .saturating_mul(2)
                    .max(requested)
                    .min(MAX_PROCESS_IMAGE_PATH_CHARS);
                if next <= capacity {
                    return None;
                }
                capacity = next;
            }
            Err(_) => return None,
        }
    }
}

fn query_working_set_from_handle(handle: HANDLE) -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: `pmc.cb` matches `size_of::<PROCESS_MEMORY_COUNTERS>()` and `handle` is valid.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            handle,
            &mut pmc,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok.as_bool() {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

fn query_creation_time_from_handle(handle: HANDLE) -> Option<u64> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `handle` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION and all
    // four `FILETIME` out-pointers point to initialized stack storage.
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok.is_ok() {
        let raw = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
        (raw != 0).then_some(raw)
    } else {
        None
    }
}

fn terminate_pid(pid: u32, expected_creation_time: Option<u64>, wait_ms: u32) -> TerminateOutcome {
    let Some(expected_ct) = expected_creation_time else {
        return TerminateOutcome::IdentityMismatch;
    };
    let mut can_sync = true;
    let handle = match unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            can_sync = false;
            match unsafe {
                OpenProcess(
                    PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    pid,
                )
            } {
                Ok(h) => h,
                Err(err) => {
                    if err.code() == ERROR_INVALID_PARAMETER.to_hresult() {
                        return TerminateOutcome::AlreadyExited;
                    }
                    return TerminateOutcome::AccessDenied;
                }
            }
        }
    };

    // Validate the exact process instance on the SAME handle we are about to terminate.
    if query_creation_time_from_handle(handle) != Some(expected_ct) {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return TerminateOutcome::IdentityMismatch;
    }

    let mut is_critical = BOOL(0);
    let critical_check = unsafe { IsProcessCritical(handle, &mut is_critical as *mut BOOL) };
    if critical_check.is_err() || is_critical.as_bool() {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return TerminateOutcome::AccessDenied;
    }

    let term_res = unsafe { TerminateProcess(handle, 1) };
    let outcome = match term_res {
        Ok(()) => {
            if can_sync && wait_ms > 0 {
                // SAFETY: `handle` was opened with PROCESS_SYNCHRONIZE.
                if unsafe { WaitForSingleObject(handle, wait_ms) == WAIT_OBJECT_0 } {
                    TerminateOutcome::Terminated
                } else {
                    TerminateOutcome::PendingExit
                }
            } else {
                TerminateOutcome::PendingExit
            }
        }
        Err(_) => {
            // On Windows, TerminateProcess returns ERROR_ACCESS_DENIED when the target process
            // is already terminating (e.g. child exiting after its parent was killed).
            let exited = can_sync && unsafe { WaitForSingleObject(handle, 50) == WAIT_OBJECT_0 };
            if exited {
                TerminateOutcome::AlreadyExited
            } else {
                TerminateOutcome::AccessDenied
            }
        }
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    outcome
}

fn collect_visible_window_titles() -> HashMap<u32, Vec<String>> {
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `EnumWindows` invokes `enum_cb` synchronously on the calling thread with
        // `lparam` pointing to the live stack-allocated `HashMap<u32, Vec<String>>` below.
        unsafe {
            let map = &mut *(lparam.0 as *mut HashMap<u32, Vec<String>>);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            let mut cloaked: u32 = 0;
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut _,
                size_of::<u32>() as u32,
            );
            if cloaked != 0 {
                return BOOL(1);
            }
            let mut title_buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, &mut title_buf);
            if len <= 0 {
                return BOOL(1);
            }
            let title = String::from_utf16_lossy(&title_buf[..len as usize])
                .trim()
                .to_string();
            if title.is_empty() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                map.entry(pid).or_default().push(title);
            }
            BOOL(1)
        }
    }

    let mut map: HashMap<u32, Vec<String>> = HashMap::new();
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut map as *mut _ as isize));
    }
    map
}

fn decode_wide_z(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn truncate_title(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn reveal_in_explorer(path: &Path, target_monitor: isize) -> Result<()> {
    let arg = format!("/select,\"{}\"", path.display());
    shell_execute_on_monitor(LaunchOptions {
        verb: "open",
        file: "explorer.exe",
        args: Some(&arg),
        dir: None,
        target_monitor,
        follow_new_window: true,
    })
    .with_context(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_proc(
        pid: u32,
        parent_pid: u32,
        name: &str,
        exe_path: Option<&str>,
        creation_time: Option<u64>,
        memory_bytes: u64,
        window_title: Option<&str>,
    ) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid,
            name: name.into(),
            exe_path: exe_path.map(str::to_string),
            creation_time,
            memory_bytes,
            threads: 8,
            instance_count: 1,
            window_title: window_title.map(str::to_string),
        }
    }

    fn sample_processes() -> Vec<ProcessInfo> {
        vec![
            mk_proc(
                4200,
                1000,
                "chrome.exe",
                Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                Some(100),
                180 * 1024 * 1024,
                Some("GitHub - Google Chrome"),
            ),
            mk_proc(
                4201,
                4200,
                "chrome.exe",
                Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                Some(105),
                512 * 1024 * 1024,
                None,
            ),
            mk_proc(
                9001,
                1000,
                "node.exe",
                Some(r"C:\Program Files\nodejs\node.exe"),
                Some(200),
                85 * 1024 * 1024,
                None,
            ),
        ]
    }

    #[test]
    fn memory_formatting_covers_kb_mb_gb_and_zero() {
        assert_eq!(format_memory_bytes(0), "—");
        assert_eq!(format_memory_bytes(512 * 1024), "512 KB");
        assert_eq!(format_memory_bytes(3 * 1024 * 1024 + 512 * 1024), "3.5 MB");
        assert_eq!(format_memory_bytes(256 * 1024 * 1024), "256 MB");
        assert_eq!(
            format_memory_bytes(2 * 1024 * 1024 * 1024 + 512 * 1024 * 1024),
            "2.5 GB"
        );
    }

    #[test]
    fn process_item_id_roundtrip() {
        let h = hash_exe_path(r"C:\Program Files\Google\Chrome\Application\chrome.exe");
        let app_id = format_app_item_id(4200, Some(999), Some(&h), "chrome.exe");
        assert_eq!(
            parse_process_item_id(&app_id).unwrap(),
            ProcessTarget::App {
                primary_pid: 4200,
                primary_creation_time: Some(999),
                exe_hash: Some(h),
                name: "chrome.exe".into(),
            }
        );

        let pid_id = format_single_pid_item_id(14208, Some(777), "Code.exe");
        assert_eq!(pid_id, "proc:14208:777:Code.exe");
        assert_eq!(
            parse_process_item_id(&pid_id).unwrap(),
            ProcessTarget::SinglePid {
                pid: 14208,
                creation_time: Some(777),
                name: "Code.exe".into(),
            }
        );

        assert!(parse_process_item_id("bad:123:0:x").is_err());
        assert!(parse_process_item_id("proc:abc:0:x").is_err());
        assert!(parse_process_item_id("proc_app:123:0::").is_err());
    }

    #[test]
    fn critical_process_guard_blocks_kernel_daemons_but_allows_user_apps() {
        assert!(is_critical_process("csrss.exe"));
        assert!(is_critical_process("LSASS.EXE"));
        assert!(is_critical_process("wininit.exe"));
        assert!(is_critical_process("svchost.exe"));
        assert!(is_critical_process("System"));
        assert!(!is_critical_process("chrome.exe"));
        assert!(!is_critical_process("Spotify.exe"));
        assert!(!is_critical_process("node.exe"));
    }

    #[test]
    fn termination_refuses_missing_creation_time() {
        assert_eq!(
            terminate_pid(u32::MAX, None, 0),
            TerminateOutcome::IdentityMismatch
        );
    }

    #[test]
    fn numeric_results_distinguish_same_name_processes_with_unknown_paths() {
        let snapshot = [
            mk_proc(101, 1, "app.exe", None, None, 0, None),
            mk_proc(103, 1, "app.exe", None, Some(20), 0, None),
        ];
        let rows = build_process_results("kill_process", &snapshot, "10", || false);
        assert_eq!(rows[0].id, "proc:101:0:app.exe");
        assert_eq!(rows[1].id, "proc:103:20:app.exe");
        assert!(
            rows.iter()
                .all(|r| r.actions.iter().all(|a| a.id != "reveal"))
        );
    }

    fn app(pid: u32, ct: Option<u64>) -> ProcessInfo {
        mk_proc(pid, 1, "app.exe", Some(r"C:\app.exe"), ct, 0, None)
    }

    fn run_group(
        snapshots: impl IntoIterator<Item = Vec<ProcessInfo>>,
        mut terminate: impl FnMut(u32, Option<u64>) -> TerminateOutcome,
    ) -> ExecOutcome {
        let mut snapshots = snapshots.into_iter();
        kill_group_with(
            101,
            Some(10),
            "app.exe",
            Some(&hash_exe_path(r"C:\app.exe")),
            || Ok(snapshots.next().expect("unexpected snapshot")),
            |pid, ct, _| terminate(pid, ct),
        )
        .unwrap()
    }

    #[test]
    fn unverified_instances_are_isolated_in_app_and_numeric_results() {
        let mut snapshot = vec![
            mk_proc(107, 1, "app.exe", None, Some(30), 0, None),
            mk_proc(109, 1, "APP.EXE", None, Some(40), 0, None),
            app(101, Some(10)),
            app(103, Some(20)),
            app(105, None),
        ];
        set_instance_counts(&mut snapshot);
        assert_eq!(
            snapshot
                .iter()
                .map(|p| p.instance_count)
                .collect::<Vec<_>>(),
            [1, 1, 2, 2, 1]
        );
        let groups = group_processes(&snapshot);
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0].pids, [101, 103]);
        assert!(
            groups[1..]
                .iter()
                .all(|g| g.exe_hash.is_none() && g.process_count == 1)
        );
        for pid in ["105", "107", "109"] {
            let rows = build_process_results("kill_process", &snapshot, pid, || false);
            assert!(rows[0].actions.iter().all(|a| a.id != "kill_all"));
        }
        let unknown = &snapshot[..2];
        assert!(
            collect_followup_seeds(
                unknown,
                "app.exe",
                None,
                &HashMap::new(),
                &HashSet::new(),
                9999
            )
            .is_empty()
        );
        assert_eq!(
            count_surviving_targets(unknown, "app.exe", None, &HashMap::new(), 9999),
            0
        );
    }

    #[test]
    fn group_requires_the_selected_pid_time_name_and_image_together() {
        let mut other_image = app(101, Some(10));
        other_image.exe_path = Some(r"C:\elsewhere\app.exe".into());
        let mut renamed = app(101, Some(10));
        renamed.name = "other.exe".into();
        for primary in [app(101, Some(11)), other_image, renamed] {
            // Another instance can have exactly the selected timestamp.
            let outcome = run_group([vec![primary, app(103, Some(10))]], |_, _| panic!());
            assert!(matches!(outcome, ExecOutcome::RefreshAndToast(_)));
        }
    }

    #[test]
    fn group_rejects_absent_selection_time_before_enumerating() {
        let outcome = kill_group_with(
            101,
            None,
            "app.exe",
            Some("hash"),
            || panic!("missing timestamp must stop the action"),
            |_, _, _| panic!(),
        )
        .unwrap();
        assert!(matches!(outcome, ExecOutcome::Toast(msg) if msg.contains("Cannot verify")));
    }

    #[test]
    fn numeric_kill_all_requires_a_verified_executable_path() {
        let snapshot = vec![
            mk_proc(101, 1, "app.exe", None, Some(10), 0, None),
            mk_proc(103, 1, "app.exe", None, Some(20), 0, None),
        ];
        let outcome = kill_group_with(
            101,
            Some(10),
            "app.exe",
            None,
            || Ok(snapshot.clone()),
            |_, _, _| panic!(),
        )
        .unwrap();
        assert!(matches!(outcome, ExecOutcome::RefreshAndToast(_)));
    }

    #[test]
    fn group_rejects_missing_or_reassigned_primary_in_snapshot() {
        for ct in [None, Some(11)] {
            let outcome = run_group([vec![app(101, ct), app(103, Some(20))]], |_, _| panic!());
            assert!(
                matches!(outcome, ExecOutcome::RefreshAndToast(msg) if msg.contains("changed"))
            );
        }
    }

    #[test]
    fn group_does_not_retry_access_denied_and_reports_pending_exits() {
        let snapshot = vec![app(101, Some(10))];
        for status in [
            TerminateOutcome::AccessDenied,
            TerminateOutcome::PendingExit,
        ] {
            let mut attempts = Vec::new();
            let outcome = run_group(
                [snapshot.clone(), snapshot.clone(), snapshot.clone()],
                |pid, ct| {
                    attempts.push((pid, ct));
                    status
                },
            );
            if status == TerminateOutcome::AccessDenied {
                assert_eq!(attempts, [(101, Some(10))]);
                assert!(
                    matches!(outcome, ExecOutcome::Toast(msg) if msg.contains("access denied"))
                );
            } else {
                assert_eq!(attempts, [(101, Some(10)); 2]);
                assert!(
                    matches!(outcome, ExecOutcome::RefreshAndToast(msg) if msg.contains("1 still exiting"))
                );
            }
        }
    }

    #[test]
    fn group_followup_includes_late_helpers_but_stops_at_explorer() {
        let initial = vec![
            app(101, Some(10)),
            mk_proc(103, 101, "Explorer.exe", None, Some(11), 0, None),
            app(105, None),
        ];
        let followup = vec![
            mk_proc(107, 103, "unrelated.exe", None, Some(20), 0, None),
            mk_proc(109, 101, "helper.exe", None, Some(21), 0, None),
            mk_proc(111, 101, "unverified.exe", None, None, 0, None),
        ];
        let mut attempts = Vec::new();
        let outcome = run_group([initial, followup, vec![]], |pid, ct| {
            attempts.push((pid, ct));
            TerminateOutcome::Terminated
        });
        assert_eq!(
            attempts,
            [(101, Some(10)), (103, Some(11)), (109, Some(21))]
        );
        assert!(
            matches!(outcome, ExecOutcome::RefreshAndToast(msg) if msg.contains("3 processes"))
        );
    }

    #[test]
    fn grouping_separates_distinct_executables_sharing_basename() {
        let procs = vec![
            mk_proc(
                100,
                1,
                "worker.exe",
                Some(r"C:\appA\worker.exe"),
                Some(10),
                200 * 1024 * 1024,
                None,
            ),
            mk_proc(
                101,
                100,
                "worker.exe",
                Some(r"C:\appA\worker.exe"),
                Some(12),
                100 * 1024 * 1024,
                None,
            ),
            mk_proc(
                200,
                1,
                "worker.exe",
                Some(r"C:\appB\worker.exe"),
                Some(20),
                50 * 1024 * 1024,
                None,
            ),
        ];
        let groups = group_processes(&procs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].exe_path.as_deref(), Some(r"C:\appA\worker.exe"));
        assert_eq!(groups[0].process_count, 2);
        assert_eq!(groups[1].exe_path.as_deref(), Some(r"C:\appB\worker.exe"));
        assert_eq!(groups[1].process_count, 1);

        let results = build_process_results("kill_process", &procs, "appb", || false);
        assert_eq!(results.len(), 1);
        assert!(results[0].subtitle.contains("appB"));
        assert_ne!(
            parse_process_item_id(&results[0].id).unwrap(),
            ProcessTarget::App {
                primary_pid: 100,
                primary_creation_time: Some(10),
                exe_hash: Some(hash_exe_path(r"C:\appA\worker.exe")),
                name: "worker.exe".into(),
            }
        );
    }

    #[test]
    fn grouping_aggregates_ram_and_prefers_root_windowed_pid() {
        let procs = sample_processes();
        let groups = group_processes(&procs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "chrome.exe");
        assert_eq!(groups[0].process_count, 2);
        assert_eq!(
            groups[0].primary_pid, 4200,
            "should pick root browser PID over heavier renderer child"
        );
        assert_eq!(groups[0].total_memory_bytes, (180 + 512) * 1024 * 1024);
        assert_eq!(
            groups[0].window_title.as_deref(),
            Some("GitHub - Google Chrome")
        );
        assert_eq!(groups[1].name, "node.exe");
    }

    #[test]
    fn process_tree_rejects_stale_reused_parent_pid_via_creation_time() {
        let snap = vec![
            // Newer process that reused PID 10 (created at t=500)
            mk_proc(10, 1, "app.exe", None, Some(500), 0, None),
            // Unrelated older process whose dead original parent had PID 10 (created at t=100 < 500)
            mk_proc(20, 10, "unrelated.exe", None, Some(100), 0, None),
            // Genuine child of PID 10 (created at t=510 >= 500)
            mk_proc(30, 10, "helper.exe", None, Some(510), 0, None),
            // Wincast self PID
            mk_proc(40, 10, "wincast.exe", None, Some(520), 0, None),
        ];
        let tree = collect_process_tree_pids(&snap, 10, 40);
        assert_eq!(
            tree,
            vec![10, 30],
            "must exclude older unrelated process and self PID"
        );
    }

    #[test]
    fn process_tree_does_not_traverse_explorer_children() {
        let snap = vec![
            mk_proc(100, 1, "explorer.exe", None, Some(10), 0, None),
            mk_proc(200, 100, "unrelated_app.exe", None, Some(20), 0, None),
            mk_proc(300, 200, "unrelated_child.exe", None, Some(30), 0, None),
        ];
        assert_eq!(collect_process_tree_pids(&snap, 100, 9999), vec![100]);
    }

    #[test]
    fn followup_seeds_catches_late_descendant_after_parent_exited_without_pid_reuse_false_positive()
    {
        let mut prior = HashMap::new();
        prior.insert(10, Some(100)); // exited parent A.exe (created at t=100)
        prior.insert(20, Some(100)); // exited parent B.exe whose PID 20 was reused at t=500

        let follow_up = vec![
            // Late helper spawned by exited parent 10 at t=120 >= 100
            mk_proc(30, 10, "helper.exe", None, Some(120), 0, None),
            // New unrelated process reusing PID 20 at t=500
            mk_proc(20, 1, "other.exe", None, Some(500), 0, None),
            // Child of the new PID 20 (must NOT be selected because PID 20 was reused)
            mk_proc(40, 20, "other_child.exe", None, Some(510), 0, None),
        ];
        let seeds =
            collect_followup_seeds(&follow_up, "A.exe", None, &prior, &HashSet::new(), 9999);
        assert_eq!(seeds, vec![30]);
    }

    #[test]
    fn parents_first_orders_supervisors_before_children() {
        let snap = vec![
            mk_proc(30, 20, "Spotify.exe", None, Some(120), 0, None),
            mk_proc(10, 1, "Spotify.exe", None, Some(100), 0, None),
            mk_proc(20, 10, "Spotify.exe", None, Some(110), 0, None),
        ];
        let ordered = order_parents_first(&snap, &[30, 20, 10]);
        assert_eq!(ordered, vec![10, 20, 30]);
    }

    #[test]
    fn single_instance_with_child_uses_tree_aware_label_and_offers_single_pid_action() {
        let procs = vec![
            mk_proc(
                100,
                1,
                "app.exe",
                Some(r"C:\apps\app.exe"),
                Some(100),
                100 * 1024 * 1024,
                None,
            ),
            mk_proc(
                200,
                100,
                "helper.exe",
                Some(r"C:\tools\helper.exe"),
                Some(110),
                10 * 1024 * 1024,
                None,
            ),
        ];
        let results = build_process_results("kill_process", &procs, "app", || false);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].actions[0].title, "Kill Process & Tree");
        assert!(results[0].actions.iter().any(|a| a.id == "kill_single"));
    }

    #[test]
    fn surviving_target_count_includes_differently_named_descendants() {
        let mut targeted = HashMap::new();
        targeted.insert(100, Some(100)); // A.exe (exited)
        targeted.insert(200, Some(110)); // helper.exe (still running)

        let final_snap = vec![mk_proc(200, 100, "helper.exe", None, Some(110), 0, None)];
        assert_eq!(
            count_surviving_targets(&final_snap, "A.exe", None, &targeted, 9999),
            1
        );
    }

    #[test]
    fn query_groups_by_app_for_text_and_shows_exact_pid_for_numeric() {
        let procs = sample_processes();

        let all = build_process_results("kill_process", &procs, "", || false);
        assert_eq!(all.len(), 2);
        assert!(all[0].id.starts_with("proc_app:4200:100:"));
        assert_eq!(all[0].badge, "692 MB");
        assert!(all[0].actions[0].title.contains("Kill All chrome.exe (2)"));
        assert!(all[0].actions.iter().any(|a| a.id == "kill_single"));

        let by_google = build_process_results("kill_process", &procs, "google", || false);
        assert_eq!(by_google.len(), 1);
        assert_eq!(by_google[0].title, "chrome.exe");

        let by_pid = build_process_results("kill_process", &procs, "4201", || false);
        assert_eq!(by_pid.len(), 1);
        assert_eq!(by_pid[0].id, "proc:4201:105:chrome.exe");
    }

    #[test]
    fn live_enumeration_returns_running_processes_excluding_self_and_critical() {
        let self_pid = current_pid();
        let list = try_enumerate_running_processes().expect("live snapshot must succeed");
        assert!(
            !list.is_empty(),
            "expected at least one running user process"
        );
        assert!(
            list.iter()
                .all(|p| p.pid != self_pid && p.pid != 0 && p.pid != 4)
        );
        assert!(list.iter().all(|p| !is_critical_process(&p.name)));
        assert!(list.iter().any(|p| p.memory_bytes > 0));
        assert!(list.iter().any(|p| p.creation_time.is_some()));
    }

    struct TempFixtureExe(std::path::PathBuf);
    impl TempFixtureExe {
        fn create(tag: &str) -> Self {
            let src = std::path::Path::new(r"C:\Windows\System32\ping.exe");
            let unique = format!(
                "wincast_kill_fixture_{}_{}_{}.exe",
                tag,
                std::process::id(),
                crate::core::now_epoch_secs()
            );
            let dst = std::env::temp_dir().join(unique);
            std::fs::copy(src, &dst).expect("copy ping.exe to isolated temp fixture");
            Self(dst)
        }
        fn file_name_str(&self) -> String {
            self.0.file_name().unwrap().to_string_lossy().into_owned()
        }
    }
    impl Drop for TempFixtureExe {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn end_to_end_query_and_kill_terminates_isolated_fixture_process() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::sync::{Arc, Mutex};

        use crate::core::engine::SearchEngine;
        use crate::core::storage::Storage;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let fixture = TempFixtureExe::create("single");
        let mut child = Command::new(&fixture.0)
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn isolated fixture process");
        let child_pid = child.id();

        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let provider = Arc::new(KillProcessProvider::new());
        let engine = SearchEngine::new(vec![provider], Arc::clone(&storage));

        let hits = engine.query(&format!("kill {child_pid}"), ViewMode::Root);
        let target = hits
            .iter()
            .find(|item| item.id.starts_with(&format!("proc:{child_pid}:")))
            .expect("spawned fixture process must appear in KillProcess query results");

        let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
        let outcome = engine
            .execute("kill_process", &target.id, "kill", &env)
            .expect("execute kill action");
        assert!(
            matches!(outcome, ExecOutcome::RefreshAndToast(ref msg) if msg.to_ascii_lowercase().contains(&fixture.file_name_str().to_ascii_lowercase())),
            "unexpected outcome: {outcome:?}"
        );

        let status = child.wait().expect("reap terminated child");
        assert!(!status.success(), "terminated process should exit non-zero");

        let scores = storage
            .lock()
            .unwrap()
            .all_frecency_scores(1_700_000_000)
            .unwrap();
        assert!(!scores.contains_key(&target.id));
    }

    #[test]
    fn end_to_end_grouped_app_kill_terminates_isolated_multi_instance_fixtures() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::sync::{Arc, Mutex};

        use crate::core::engine::SearchEngine;
        use crate::core::storage::Storage;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let fixture = TempFixtureExe::create("group");
        let fixture_name = fixture.file_name_str();
        let mut p1 = Command::new(&fixture.0)
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn first isolated fixture");
        let mut p2 = Command::new(&fixture.0)
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn second isolated fixture");

        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let provider = Arc::new(KillProcessProvider::new());
        let engine = SearchEngine::new(vec![provider], Arc::clone(&storage));

        let hits = engine.query(&format!("kill {fixture_name}"), ViewMode::Root);
        let group_item = hits
            .iter()
            .find(|item| {
                item.id.starts_with("proc_app:") && item.title.eq_ignore_ascii_case(&fixture_name)
            })
            .expect("grouped fixture entry must appear");
        assert!(group_item.actions[0].title.contains("Kill All"));

        let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
        let outcome = engine
            .execute("kill_process", &group_item.id, "kill", &env)
            .expect("execute grouped kill");
        assert!(
            matches!(outcome, ExecOutcome::RefreshAndToast(ref msg) if msg.to_ascii_lowercase().contains(&fixture_name.to_ascii_lowercase())),
            "unexpected outcome: {outcome:?}"
        );

        assert!(!p1.wait().expect("wait p1").success());
        assert!(!p2.wait().expect("wait p2").success());
    }
}
