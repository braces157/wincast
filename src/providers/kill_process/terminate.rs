use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::core::types::ExecOutcome;

use super::identity::{
    ProcessInfo, is_critical_process, is_protected_pid_or_name, matches_app_group,
};
use super::snapshot::{
    collect_multi_root_tree_pids, collect_process_tree_pids, order_parents_first,
};
use super::win32::{TerminateOutcome, current_pid, terminate_pid, try_enumerate_running_processes};

/// Terminates all instances matching `(name, exe_hash)` plus their verified non-critical
/// descendant trees. Kills root/supervisor processes first so multi-process apps (Chromium,
/// Electron, Spotify) cannot respawn crashed children, then runs a mop-up sweep that also
/// catches late-spawned descendants whose parent already exited.
pub(super) fn kill_app_group_and_trees(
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

pub(super) fn kill_group_with(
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

pub(super) fn kill_single_pid_or_tree(
    pid: u32,
    expected_creation_time: Option<u64>,
    expected_name: &str,
    include_tree: bool,
) -> Result<ExecOutcome> {
    kill_single_with(
        pid,
        expected_creation_time,
        expected_name,
        include_tree,
        try_enumerate_running_processes,
        terminate_pid,
    )
}

pub(super) fn kill_single_with(
    pid: u32,
    expected_creation_time: Option<u64>,
    expected_name: &str,
    include_tree: bool,
    mut enumerate: impl FnMut() -> Result<Vec<ProcessInfo>>,
    mut terminate: impl FnMut(u32, Option<u64>, u32) -> TerminateOutcome,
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
    let snapshot = enumerate().context("Failed to enumerate running processes")?;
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
    let mut targeted_identities: HashMap<u32, Option<u64>> = HashMap::new();
    for &tpid in &targets {
        targeted_identities.insert(tpid, ct_by_pid.get(&tpid).copied().flatten());
    }
    let mut total = targets.len();
    let mut exited = 0usize;
    let mut pending = 0usize;
    let mut mismatched = 0usize;
    let mut denied_pids: HashSet<u32> = HashSet::new();

    for (idx, &tpid) in targets.iter().enumerate() {
        let wait_ms = if idx == 0 { 250 } else { 50 };
        let ct = ct_by_pid.get(&tpid).copied().flatten();
        match terminate(tpid, ct, wait_ms) {
            TerminateOutcome::Terminated | TerminateOutcome::AlreadyExited => exited += 1,
            TerminateOutcome::PendingExit => pending += 1,
            TerminateOutcome::IdentityMismatch => mismatched += 1,
            TerminateOutcome::AccessDenied => {
                denied_pids.insert(tpid);
            }
        }
    }

    if include_tree && (exited > 0 || pending > 0) {
        std::thread::sleep(Duration::from_millis(80));
        if let Ok(follow_up) = enumerate() {
            let explorer_pids: HashSet<u32> = snapshot
                .iter()
                .filter(|p| p.name.eq_ignore_ascii_case("explorer.exe"))
                .map(|p| p.pid)
                .collect();
            let straggler_seeds: Vec<u32> = collect_descendant_followup_seeds(
                &follow_up,
                expected_name,
                &targeted_identities,
                &denied_pids,
                self_pid,
            )
            .into_iter()
            .filter(|spid| {
                !follow_up
                    .iter()
                    .any(|p| p.pid == *spid && explorer_pids.contains(&p.parent_pid))
            })
            .collect();
            if !straggler_seeds.is_empty() {
                let extra = collect_multi_root_tree_pids(&follow_up, &straggler_seeds, self_pid);
                let follow_ct: HashMap<u32, Option<u64>> =
                    follow_up.iter().map(|p| (p.pid, p.creation_time)).collect();
                for &extra_pid in &order_parents_first(&follow_up, &extra) {
                    if denied_pids.contains(&extra_pid) {
                        continue;
                    }
                    let Some(ct) = follow_ct.get(&extra_pid).copied().flatten() else {
                        continue;
                    };
                    if targeted_identities.insert(extra_pid, Some(ct)).is_none() {
                        total += 1;
                    }
                    match terminate(extra_pid, Some(ct), 100) {
                        TerminateOutcome::Terminated | TerminateOutcome::AlreadyExited => {
                            exited += 1
                        }
                        TerminateOutcome::PendingExit => pending += 1,
                        TerminateOutcome::IdentityMismatch => mismatched += 1,
                        TerminateOutcome::AccessDenied => {
                            denied_pids.insert(extra_pid);
                        }
                    }
                }
            }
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

fn collect_descendant_followup_seeds(
    follow_up: &[ProcessInfo],
    name: &str,
    prior_targets: &HashMap<u32, Option<u64>>,
    denied_pids: &HashSet<u32>,
    self_pid: u32,
) -> Vec<u32> {
    if name.eq_ignore_ascii_case("explorer.exe") {
        return Vec::new();
    }
    let live_by_pid: HashMap<u32, &ProcessInfo> = follow_up.iter().map(|p| (p.pid, p)).collect();
    let mut seeds = Vec::new();
    for p in follow_up {
        if p.pid == self_pid || denied_pids.contains(&p.pid) || is_critical_process(&p.name) {
            continue;
        }
        if let Some(Some(parent_ct)) = prior_targets.get(&p.parent_pid) {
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

/// Finds straggler seeds in `follow_up`: either processes still matching `(name, exe_hash)` OR
/// late-spawned children whose parent was in `prior_targets` with a verified creation timestamp
/// (never matching a reused parent PID).
pub(super) fn collect_followup_seeds(
    follow_up: &[ProcessInfo],
    name: &str,
    exe_hash: Option<&str>,
    prior_targets: &HashMap<u32, Option<u64>>,
    denied_pids: &HashSet<u32>,
    self_pid: u32,
) -> Vec<u32> {
    let mut seeds =
        collect_descendant_followup_seeds(follow_up, name, prior_targets, denied_pids, self_pid);
    for p in follow_up {
        if p.pid == self_pid || denied_pids.contains(&p.pid) || is_critical_process(&p.name) {
            continue;
        }
        if matches_app_group(p, name, exe_hash) && !seeds.contains(&p.pid) {
            seeds.push(p.pid);
        }
    }
    seeds
}

pub(super) fn count_surviving_targets(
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
