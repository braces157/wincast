use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
    WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject,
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
    "lsass.exe",
    "winlogon.exe",
    "fontdrvhost.exe",
    "dwm.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub memory_bytes: u64,
    pub threads: u32,
    pub instance_count: usize,
    pub window_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessGroup {
    pub name: String,
    pub primary_pid: u32,
    pub parent_pid: u32,
    pub exe_path: Option<String>,
    pub total_memory_bytes: u64,
    pub total_threads: u32,
    pub process_count: usize,
    pub window_title: Option<String>,
    pub all_window_titles: Vec<String>,
    pub pids: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessTarget {
    /// Grouped application entry (kills all instances + descendant trees on Enter).
    App { primary_pid: u32, name: String },
    /// Specific single PID (used when the user filters by numeric PID).
    SinglePid { pid: u32, name: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminateOutcome {
    Terminated,
    AlreadyExited,
    AccessDenied,
}

pub struct KillProcessProvider;

impl KillProcessProvider {
    pub fn new() -> Self {
        Self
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
        let processes = enumerate_running_processes();
        build_process_results(self.id(), &processes, &ctx.query, || ctx.is_cancelled())
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        let target = parse_process_item_id(item_id)?;
        let (pid, name, is_app_group) = match &target {
            ProcessTarget::App { primary_pid, name } => (*primary_pid, name.as_str(), true),
            ProcessTarget::SinglePid { pid, name } => (*pid, name.as_str(), false),
        };

        match action_id {
            "" | "kill" => {
                if is_app_group {
                    kill_all_instances_and_trees(name)
                } else {
                    kill_single_pid_or_tree(pid, name, true)
                }
            }
            "kill_all" => kill_all_instances_and_trees(name),
            "kill_tree" => kill_single_pid_or_tree(pid, name, true),
            "kill_single" => kill_single_pid_or_tree(pid, name, false),
            "copy_pid" => Ok(ExecOutcome::CopyAndToast {
                text: pid.to_string(),
                toast: format!("Copied PID {pid}"),
            }),
            "reveal" => {
                let exe = query_process_image(pid)
                    .or_else(|| {
                        enumerate_running_processes()
                            .into_iter()
                            .find(|p| p.name.eq_ignore_ascii_case(name) && p.exe_path.is_some())
                            .and_then(|p| p.exe_path)
                    })
                    .ok_or_else(|| {
                        anyhow!("Executable path unavailable for {name} (PID {pid})")
                    })?;
                reveal_in_explorer(Path::new(&exe), env.target_monitor)?;
                Ok(ExecOutcome::Hide)
            }
            "refresh" => Ok(ExecOutcome::RefreshResults),
            other => Err(anyhow!("Unknown kill-process action: {other}")),
        }
    }
}

/// Terminates all instances matching `name` plus their non-critical descendant trees.
/// Kills root/parent processes first so supervisors (Chromium, Electron, Spotify) cannot
/// respawn crashed renderers, then performs a short mop-up pass for any late-spawning children.
fn kill_all_instances_and_trees(name: &str) -> Result<ExecOutcome> {
    if is_critical_process(name) {
        return Ok(ExecOutcome::Toast(format!(
            "Refused to kill protected process {name}"
        )));
    }
    let self_pid = current_pid();
    let snapshot = enumerate_running_processes();
    let seed_pids: Vec<u32> = snapshot
        .iter()
        .filter(|p| {
            p.pid != self_pid
                && p.name.eq_ignore_ascii_case(name)
                && !is_critical_process(&p.name)
        })
        .map(|p| p.pid)
        .collect();
    if seed_pids.is_empty() {
        return Ok(ExecOutcome::RefreshAndToast(format!(
            "No running instances of {name} found"
        )));
    }

    let target_pids = collect_multi_root_tree_pids(&snapshot, &seed_pids, self_pid);
    let ordered = order_parents_first(&snapshot, &target_pids);
    let total = ordered.len();

    let mut terminated_or_gone = 0usize;
    let mut denied_pids: HashSet<u32> = HashSet::new();

    for (idx, &target_pid) in ordered.iter().enumerate() {
        // Wait slightly longer on the first few root/supervisor processes so they cannot
        // respawn children before the remaining processes are terminated.
        let wait_ms = if idx < 3 { 150 } else { 30 };
        match terminate_pid(target_pid, wait_ms) {
            TerminateOutcome::Terminated | TerminateOutcome::AlreadyExited => {
                terminated_or_gone += 1;
            }
            TerminateOutcome::AccessDenied => {
                denied_pids.insert(target_pid);
            }
        }
    }

    // Brief settle + mop-up pass for any child that was mid-spawn during pass 1.
    std::thread::sleep(Duration::from_millis(80));
    let follow_up = enumerate_running_processes();
    let straggler_seeds: Vec<u32> = follow_up
        .iter()
        .filter(|p| {
            p.pid != self_pid
                && !denied_pids.contains(&p.pid)
                && p.name.eq_ignore_ascii_case(name)
                && !is_critical_process(&p.name)
        })
        .map(|p| p.pid)
        .collect();
    if !straggler_seeds.is_empty() {
        let extra = collect_multi_root_tree_pids(&follow_up, &straggler_seeds, self_pid);
        for &pid in &order_parents_first(&follow_up, &extra) {
            if !denied_pids.contains(&pid) {
                let _ = terminate_pid(pid, 100);
            }
        }
    }

    let remaining_same_name = enumerate_running_processes()
        .into_iter()
        .filter(|p| p.pid != self_pid && p.name.eq_ignore_ascii_case(name))
        .count();

    if terminated_or_gone == 0 && remaining_same_name > 0 {
        Ok(ExecOutcome::Toast(format!(
            "Cannot kill {name}: access denied (elevated/protected)"
        )))
    } else if remaining_same_name == 0 {
        if total == 1 {
            Ok(ExecOutcome::RefreshAndToast(format!("Killed {name}")))
        } else {
            Ok(ExecOutcome::RefreshAndToast(format!(
                "Killed {name} ({total} processes)"
            )))
        }
    } else {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Killed {name} ({remaining_same_name} elevated/protected remaining)"
        )))
    }
}

fn kill_single_pid_or_tree(pid: u32, expected_name: &str, include_tree: bool) -> Result<ExecOutcome> {
    if is_protected_pid_or_name(pid, expected_name) {
        return Ok(ExecOutcome::Toast(format!(
            "Refused to kill protected process {expected_name} (PID {pid})"
        )));
    }
    let snapshot = enumerate_running_processes();
    let Some(live) = snapshot.iter().find(|p| p.pid == pid) else {
        return Ok(ExecOutcome::RefreshAndToast(format!(
            "{expected_name} (PID {pid}) already exited"
        )));
    };
    if !live.name.eq_ignore_ascii_case(expected_name) {
        return Ok(ExecOutcome::RefreshAndToast(format!(
            "PID {pid} was reassigned to {}; list refreshed",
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

    let total = targets.len();
    let mut exited = 0usize;
    for (idx, &tpid) in targets.iter().enumerate() {
        let wait_ms = if idx == 0 { 200 } else { 40 };
        match terminate_pid(tpid, wait_ms) {
            TerminateOutcome::Terminated | TerminateOutcome::AlreadyExited => exited += 1,
            TerminateOutcome::AccessDenied => {}
        }
    }

    if exited == 0 {
        Ok(ExecOutcome::Toast(format!(
            "Cannot kill {} (PID {pid}): access denied (elevated/protected)",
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
    } else {
        Ok(ExecOutcome::RefreshAndToast(format!(
            "Killed {exited} of {total} processes in {} tree",
            live.name
        )))
    }
}

/// Groups running processes by executable name (case-insensitive) so multi-process apps
/// (Chrome, Spotify, Edge, VS Code, Discord) appear as one clean entry with aggregated RAM.
pub fn group_processes(processes: &[ProcessInfo]) -> Vec<ProcessGroup> {
    let mut by_name: HashMap<String, Vec<&ProcessInfo>> = HashMap::new();
    for p in processes {
        by_name.entry(p.name.to_ascii_lowercase()).or_default().push(p);
    }

    let mut groups = Vec::with_capacity(by_name.len());
    for (_, members) in by_name {
        let member_pids: HashSet<u32> = members.iter().map(|p| p.pid).collect();

        // Pick the best primary PID: prefer a root process (parent not in group) with a visible
        // window, then a root process with the highest memory, then highest memory overall.
        let Some(primary) = members
            .iter()
            .copied()
            .max_by_key(|p| {
                let is_root = !member_pids.contains(&p.parent_pid);
                let has_window = p.window_title.is_some();
                (is_root, has_window, p.memory_bytes)
            })
        else {
            continue;
        };

        let total_memory_bytes: u64 =
            members.iter().fold(0u64, |acc, p| acc.saturating_add(p.memory_bytes));
        let total_threads: u32 =
            members.iter().fold(0u32, |acc, p| acc.saturating_add(p.threads));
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
            parent_pid: primary.parent_pid,
            exe_path,
            total_memory_bytes,
            total_threads,
            process_count: members.len(),
            window_title,
            all_window_titles,
            pids,
        });
    }

    groups.sort_by(|a, b| {
        b.total_memory_bytes
            .cmp(&a.total_memory_bytes)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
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
        let mut subtitle_parts = Vec::with_capacity(3);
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
        } else {
            "Kill Process".to_string()
        };
        let mut actions = vec![ActionItem::destructive("kill", primary_label, "Enter")];
        if group.process_count > 1 {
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
            id: format_app_item_id(group.primary_pid, &group.name),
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

        let mut actions = vec![ActionItem::destructive("kill", "Kill Process & Tree", "Enter")];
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
            id: format_single_pid_item_id(proc.pid, &proc.name),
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

pub fn format_app_item_id(primary_pid: u32, name: &str) -> String {
    format!("proc_app:{primary_pid}:{name}")
}

pub fn format_single_pid_item_id(pid: u32, name: &str) -> String {
    format!("proc:{pid}:{name}")
}

pub fn parse_process_item_id(id: &str) -> Result<ProcessTarget> {
    if let Some(rest) = id.strip_prefix("proc_app:") {
        let (pid, name) = parse_pid_name_tail(rest, id)?;
        return Ok(ProcessTarget::App { primary_pid: pid, name });
    }
    if let Some(rest) = id.strip_prefix("proc:") {
        let (pid, name) = parse_pid_name_tail(rest, id)?;
        return Ok(ProcessTarget::SinglePid { pid, name });
    }
    Err(anyhow!("Invalid process item id: {id}"))
}

fn parse_pid_name_tail(rest: &str, full_id: &str) -> Result<(u32, String)> {
    let (pid_str, name) = rest
        .split_once(':')
        .ok_or_else(|| anyhow!("Malformed process item id: {full_id}"))?;
    let pid: u32 = pid_str
        .parse()
        .map_err(|_| anyhow!("Invalid PID in process item id: {full_id}"))?;
    if name.is_empty() {
        return Err(anyhow!("Missing process name in id: {full_id}"));
    }
    Ok((pid, name.to_string()))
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

/// Collects `root_pid` and all non-critical, non-self descendant PIDs in BFS order.
pub fn collect_process_tree_pids(
    snapshot: &[ProcessInfo],
    root_pid: u32,
    self_pid: u32,
) -> Vec<u32> {
    collect_multi_root_tree_pids(snapshot, &[root_pid], self_pid)
}

/// Collects all `seed_pids` and all non-critical, non-self descendant PIDs.
pub fn collect_multi_root_tree_pids(
    snapshot: &[ProcessInfo],
    seed_pids: &[u32],
    self_pid: u32,
) -> Vec<u32> {
    let mut children_by_parent: HashMap<u32, Vec<&ProcessInfo>> = HashMap::new();
    for p in snapshot {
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
        if let Some(kids) = children_by_parent.get(&pid) {
            for kid in kids {
                if kid.pid != self_pid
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
    let parent_of: HashMap<u32, u32> = snapshot.iter().map(|p| (p.pid, p.parent_pid)).collect();

    let depth_of = |pid: u32| -> usize {
        let mut cur = pid;
        let mut depth = 0usize;
        let mut seen = HashSet::new();
        seen.insert(cur);
        while let Some(&ppid) = parent_of.get(&cur) {
            if !target_set.contains(&ppid) || !seen.insert(ppid) {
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
    let self_pid = current_pid();
    let window_titles = collect_visible_window_titles();

    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(h) if h != INVALID_HANDLE_VALUE => h,
        _ => return Vec::new(),
    };

    let mut raw = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    // SAFETY: `snapshot` is a valid ToolHelp handle checked against INVALID_HANDLE_VALUE,
    // `entry.dwSize` is initialized before each call, and `snapshot` is closed before returning.
    unsafe {
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let pid = entry.th32ProcessID;
                let name = decode_wide_z(&entry.szExeFile);
                if pid != 0
                    && pid != 4
                    && pid != self_pid
                    && !name.is_empty()
                    && !is_critical_process(&name)
                {
                    let (exe_path, memory_bytes) = query_process_details(pid);
                    raw.push(ProcessInfo {
                        pid,
                        parent_pid: entry.th32ParentProcessID,
                        name,
                        exe_path,
                        memory_bytes,
                        threads: entry.cntThreads,
                        instance_count: 1,
                        window_title: window_titles.get(&pid).cloned(),
                    });
                }
                entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    for p in &raw {
        *counts.entry(p.name.to_ascii_lowercase()).or_insert(0) += 1;
    }
    for p in &mut raw {
        p.instance_count = *counts.get(&p.name.to_ascii_lowercase()).unwrap_or(&1);
    }

    raw.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    raw
}

fn query_process_details(pid: u32) -> (Option<String>, u64) {
    let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return (None, 0),
    };
    let exe_path = query_image_from_handle(handle);
    let mem_bytes = query_working_set_from_handle(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    (exe_path, mem_bytes)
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
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `handle` is an open process handle with PROCESS_QUERY_LIMITED_INFORMATION;
    // `buf` is valid for `len` UTF-16 code units and `len` receives the written length.
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    };
    if ok.is_ok() && len > 0 {
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    } else {
        None
    }
}

fn query_working_set_from_handle(handle: HANDLE) -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: `pmc.cb` matches `size_of::<PROCESS_MEMORY_COUNTERS>()` and `handle` is valid.
    let ok = unsafe {
        K32GetProcessMemoryInfo(handle, &mut pmc, size_of::<PROCESS_MEMORY_COUNTERS>() as u32)
    };
    if ok.as_bool() {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

fn terminate_pid(pid: u32, wait_ms: u32) -> TerminateOutcome {
    let handle = match unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) }
        .or_else(|_| unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) })
    {
        Ok(h) => h,
        Err(err) => {
            if err.code() == ERROR_INVALID_PARAMETER.to_hresult() {
                return TerminateOutcome::AlreadyExited;
            }
            return TerminateOutcome::AccessDenied;
        }
    };
    let term_res = unsafe { TerminateProcess(handle, 1) };
    let outcome = match term_res {
        Ok(()) => {
            if wait_ms > 0 {
                unsafe {
                    let _ = WaitForSingleObject(handle, wait_ms);
                }
            }
            TerminateOutcome::Terminated
        }
        Err(_) => {
            // On Windows, TerminateProcess returns ERROR_ACCESS_DENIED when the target process
            // is already terminating (e.g. child exiting after its parent was killed).
            let exited = unsafe { WaitForSingleObject(handle, 50) == WAIT_OBJECT_0 };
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

fn collect_visible_window_titles() -> HashMap<u32, String> {
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `EnumWindows` invokes `enum_cb` synchronously on the calling thread with
        // `lparam` pointing to the live stack-allocated `HashMap<u32, String>` below.
        unsafe {
            let map = &mut *(lparam.0 as *mut HashMap<u32, String>);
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
            let title = String::from_utf16_lossy(&title_buf[..len as usize]).trim().to_string();
            if title.is_empty() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                map.entry(pid).or_insert(title);
            }
            BOOL(1)
        }
    }

    let mut map: HashMap<u32, String> = HashMap::new();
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

    fn sample_processes() -> Vec<ProcessInfo> {
        vec![
            ProcessInfo {
                pid: 4200,
                parent_pid: 1000,
                name: "chrome.exe".into(),
                exe_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
                memory_bytes: 180 * 1024 * 1024,
                threads: 32,
                instance_count: 2,
                window_title: Some("GitHub - Google Chrome".into()),
            },
            ProcessInfo {
                pid: 4201,
                parent_pid: 4200,
                name: "chrome.exe".into(),
                exe_path: Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".into()),
                memory_bytes: 512 * 1024 * 1024,
                threads: 14,
                instance_count: 2,
                window_title: None,
            },
            ProcessInfo {
                pid: 9001,
                parent_pid: 1000,
                name: "node.exe".into(),
                exe_path: Some(r"C:\Program Files\nodejs\node.exe".into()),
                memory_bytes: 85 * 1024 * 1024,
                threads: 11,
                instance_count: 1,
                window_title: None,
            },
        ]
    }

    #[test]
    fn memory_formatting_covers_kb_mb_gb_and_zero() {
        assert_eq!(format_memory_bytes(0), "—");
        assert_eq!(format_memory_bytes(512 * 1024), "512 KB");
        assert_eq!(format_memory_bytes(3 * 1024 * 1024 + 512 * 1024), "3.5 MB");
        assert_eq!(format_memory_bytes(256 * 1024 * 1024), "256 MB");
        assert_eq!(format_memory_bytes(2 * 1024 * 1024 * 1024 + 512 * 1024 * 1024), "2.5 GB");
    }

    #[test]
    fn process_item_id_roundtrip() {
        let app_id = format_app_item_id(4200, "chrome.exe");
        assert_eq!(app_id, "proc_app:4200:chrome.exe");
        assert_eq!(
            parse_process_item_id(&app_id).unwrap(),
            ProcessTarget::App { primary_pid: 4200, name: "chrome.exe".into() }
        );

        let pid_id = format_single_pid_item_id(14208, "Code.exe");
        assert_eq!(pid_id, "proc:14208:Code.exe");
        assert_eq!(
            parse_process_item_id(&pid_id).unwrap(),
            ProcessTarget::SinglePid { pid: 14208, name: "Code.exe".into() }
        );

        assert!(parse_process_item_id("bad:123:x").is_err());
        assert!(parse_process_item_id("proc:abc:x").is_err());
        assert!(parse_process_item_id("proc_app:123:").is_err());
    }

    #[test]
    fn critical_process_guard_blocks_kernel_daemons_but_allows_user_apps() {
        assert!(is_critical_process("csrss.exe"));
        assert!(is_critical_process("LSASS.EXE"));
        assert!(is_critical_process("wininit.exe"));
        assert!(is_critical_process("System"));
        assert!(!is_critical_process("chrome.exe"));
        assert!(!is_critical_process("Spotify.exe"));
        assert!(!is_critical_process("node.exe"));
    }

    #[test]
    fn grouping_aggregates_ram_and_prefers_root_windowed_pid() {
        let procs = sample_processes();
        let groups = group_processes(&procs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "chrome.exe");
        assert_eq!(groups[0].process_count, 2);
        assert_eq!(groups[0].primary_pid, 4200, "should pick root browser PID over heavier renderer child");
        assert_eq!(groups[0].total_memory_bytes, (180 + 512) * 1024 * 1024);
        assert_eq!(groups[0].window_title.as_deref(), Some("GitHub - Google Chrome"));
        assert_eq!(groups[1].name, "node.exe");
    }

    #[test]
    fn parents_first_orders_supervisors_before_children_and_excludes_self() {
        let snap = vec![
            ProcessInfo {
                pid: 30, parent_pid: 20, name: "Spotify.exe".into(),
                exe_path: None, memory_bytes: 0, threads: 1, instance_count: 3, window_title: None,
            },
            ProcessInfo {
                pid: 10, parent_pid: 1, name: "Spotify.exe".into(),
                exe_path: None, memory_bytes: 0, threads: 1, instance_count: 3, window_title: None,
            },
            ProcessInfo {
                pid: 20, parent_pid: 10, name: "Spotify.exe".into(),
                exe_path: None, memory_bytes: 0, threads: 1, instance_count: 3, window_title: None,
            },
            ProcessInfo {
                pid: 40, parent_pid: 10, name: "wincast.exe".into(),
                exe_path: None, memory_bytes: 0, threads: 1, instance_count: 1, window_title: None,
            },
        ];
        let tree = collect_process_tree_pids(&snap, 10, 40);
        assert_eq!(tree, vec![10, 20, 30]);
        let ordered = order_parents_first(&snap, &[30, 20, 10]);
        assert_eq!(ordered, vec![10, 20, 30]);
    }

    #[test]
    fn query_groups_by_app_for_text_and_shows_exact_pid_for_numeric() {
        let procs = sample_processes();

        // Empty query groups Chrome's 2 processes into 1 entry sorted above node.exe by total RAM.
        let all = build_process_results("kill_process", &procs, "", || false);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "proc_app:4200:chrome.exe");
        assert_eq!(all[0].badge, "692 MB");
        assert!(all[0].actions[0].title.contains("Kill All chrome.exe (2)"));
        assert!(all[0].actions.iter().any(|a| a.id == "kill_single"));

        // Searching "google" matches Chrome via window title & executable path.
        let by_google = build_process_results("kill_process", &procs, "google", || false);
        assert_eq!(by_google.len(), 1);
        assert_eq!(by_google[0].id, "proc_app:4200:chrome.exe");

        // Numeric query targets exact single PID.
        let by_pid = build_process_results("kill_process", &procs, "4201", || false);
        assert_eq!(by_pid.len(), 1);
        assert_eq!(by_pid[0].id, "proc:4201:chrome.exe");
    }

    #[test]
    fn live_enumeration_returns_running_processes_excluding_self_and_critical() {
        let self_pid = current_pid();
        let list = enumerate_running_processes();
        assert!(!list.is_empty(), "expected at least one running user process");
        assert!(list.iter().all(|p| p.pid != self_pid && p.pid != 0 && p.pid != 4));
        assert!(list.iter().all(|p| !is_critical_process(&p.name)));
        assert!(list.iter().any(|p| p.memory_bytes > 0));
    }

    static LIVE_KILL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn end_to_end_query_and_kill_terminates_spawned_child_process() {
        let _guard = LIVE_KILL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::sync::{Arc, Mutex};

        use crate::core::engine::SearchEngine;
        use crate::core::storage::Storage;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn benign ping child process");
        let child_pid = child.id();

        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let provider = Arc::new(KillProcessProvider::new());
        let engine = SearchEngine::new(vec![provider], Arc::clone(&storage));

        // 1. Numeric prefix query `kill <pid>` routes to KillProcess mode and locates the live child.
        let hits = engine.query(&format!("kill {child_pid}"), ViewMode::Root);
        let target = hits
            .iter()
            .find(|item| item.id.starts_with(&format!("proc:{child_pid}:")))
            .expect("spawned child process must appear in KillProcess query results");

        // 2. Executing `kill` terminates the child (and any attached conhost) and returns RefreshAndToast.
        let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
        let outcome = engine
            .execute("kill_process", &target.id, "kill", &env)
            .expect("execute kill action");
        assert!(
            matches!(outcome, ExecOutcome::RefreshAndToast(ref msg) if msg.to_ascii_lowercase().contains("ping.exe")),
            "unexpected outcome: {outcome:?}"
        );

        let status = child.wait().expect("reap terminated child");
        assert!(!status.success(), "terminated process should exit non-zero");

        // 3. Killed PID is not recorded in frecency storage.
        let scores = storage.lock().unwrap().all_frecency_scores(1_700_000_000).unwrap();
        assert!(!scores.contains_key(&target.id));
    }

    #[test]
    fn end_to_end_grouped_app_kill_terminates_parent_and_children_together() {
        let _guard = LIVE_KILL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::sync::{Arc, Mutex};

        use crate::core::engine::SearchEngine;
        use crate::core::storage::Storage;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut p1 = Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn first ping");
        let mut p2 = Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn second ping");

        let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
        let provider = Arc::new(KillProcessProvider::new());
        let engine = SearchEngine::new(vec![provider], Arc::clone(&storage));

        let hits = engine.query("kill ping", ViewMode::Root);
        let group_item = hits
            .iter()
            .find(|item| item.id.starts_with("proc_app:") && item.title.eq_ignore_ascii_case("ping.exe"))
            .expect("grouped ping.exe entry must appear");
        assert!(group_item.actions[0].title.contains("Kill All"));

        let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
        let outcome = engine
            .execute("kill_process", &group_item.id, "kill", &env)
            .expect("execute grouped kill");
        assert!(
            matches!(outcome, ExecOutcome::RefreshAndToast(ref msg) if msg.to_ascii_lowercase().contains("ping.exe")),
            "unexpected outcome: {outcome:?}"
        );

        assert!(!p1.wait().expect("wait p1").success());
        assert!(!p2.wait().expect("wait p2").success());
    }
}
