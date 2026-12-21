use std::collections::{HashMap, HashSet};

use super::snapshot::set_instance_counts;
use super::terminate::{
    collect_followup_seeds, count_surviving_targets, kill_group_with, kill_single_with,
};
use super::win32::{TerminateOutcome, current_pid, terminate_pid};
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
        assert!(matches!(outcome, ExecOutcome::RefreshAndToast(msg) if msg.contains("changed")));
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
            assert!(matches!(outcome, ExecOutcome::Toast(msg) if msg.contains("access denied")));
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
    assert!(matches!(outcome, ExecOutcome::RefreshAndToast(msg) if msg.contains("3 processes")));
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
fn followup_seeds_catches_late_descendant_after_parent_exited_without_pid_reuse_false_positive() {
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
    let seeds = collect_followup_seeds(&follow_up, "A.exe", None, &prior, &HashSet::new(), 9999);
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

#[test]
fn single_tree_kill_catches_late_spawned_descendant_without_name_grouping() {
    let first = vec![
        mk_proc(100, 1, "worker.exe", None, Some(500), 1024, None),
        mk_proc(200, 1, "worker.exe", None, Some(501), 1024, None),
    ];
    let second = vec![
        mk_proc(101, 100, "helper.exe", None, Some(510), 512, None),
        mk_proc(200, 1, "worker.exe", None, Some(501), 1024, None),
    ];
    let mut snaps = vec![first, second].into_iter();
    let mut killed = Vec::new();
    let outcome = kill_single_with(
        100,
        Some(500),
        "worker.exe",
        true,
        || Ok(snaps.next().unwrap_or_default()),
        |pid, _ct, _wait| {
            killed.push(pid);
            TerminateOutcome::Terminated
        },
    )
    .unwrap();
    assert_eq!(killed, vec![100, 101]);
    assert!(
        matches!(outcome, ExecOutcome::RefreshAndToast(ref msg) if msg.contains("2 processes"))
    );
}
