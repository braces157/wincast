use std::collections::{HashMap, HashSet, VecDeque};

use super::identity::{GroupKey, ProcessInfo, is_critical_process};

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

pub(super) fn set_instance_counts(processes: &mut [ProcessInfo]) {
    let mut counts = HashMap::new();
    for p in processes.iter() {
        *counts.entry(p.group_key()).or_insert(0) += 1;
    }
    for p in processes {
        p.instance_count = counts[&p.group_key()];
    }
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
