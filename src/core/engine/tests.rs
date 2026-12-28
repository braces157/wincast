use super::routing::strip_file_operator_tokens;
use super::*;
use crate::core::types::{IconSource, PreviewContent};
use std::sync::mpsc;

struct StaticProvider {
    id: &'static str,
    mode: ViewMode,
    items: Vec<ResultItem>,
    abort_check: bool,
}

impl Provider for StaticProvider {
    fn id(&self) -> &'static str {
        self.id
    }
    fn supports_mode(&self, mode: &ViewMode) -> bool {
        *mode == self.mode
    }
    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if self.abort_check {
            ctx.cancel_gen.fetch_add(1, Ordering::SeqCst);
        }
        self.items.clone()
    }
    fn execute(&self, _: &str, _: &str, _: &ExecEnv) -> Result<ExecOutcome> {
        Ok(ExecOutcome::Hide)
    }
}

fn item(id: &str, title: &str) -> ResultItem {
    ResultItem {
        id: id.into(),
        provider_id: "apps",
        title: title.into(),
        subtitle: String::new(),
        badge: "App".into(),
        icon: IconSource::None,
        score: 0,
        preview: PreviewContent::None,
        actions: Vec::new(),
        keywords: Vec::new(),
    }
}

#[test]
fn dynamic_execution_payload_is_not_frecency_identity() {
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let provider = Arc::new(StaticProvider {
        id: "test",
        mode: ViewMode::Root,
        abort_check: false,
        items: vec![item("app:a", "Alpha"), item("script:x::arg=other", "Zulu")],
    });
    let engine = SearchEngine::new(vec![provider], storage.clone());
    let env = ExecEnv::new(0, storage.clone(), Default::default());
    assert_eq!(engine.query("", ViewMode::Root)[0].id, "app:a");
    for id in [
        "util:copy:private",
        "util:secret:private",
        "ai:ask:private",
        "ai:private",
        "script:x::arg=private",
    ] {
        engine.execute("test", id, "run", &env).unwrap();
    }
    assert_eq!(
        engine.query("", ViewMode::Root)[0].id,
        "script:x::arg=other"
    );
    let scores = storage
        .lock()
        .unwrap()
        .all_frecency_scores(now_epoch_secs())
        .unwrap();
    assert_eq!(scores.len(), 2);
    assert!(scores.contains_key("ai:ask") && scores.contains_key("script:x"));
}

#[test]
fn worker_latest_generation_wins_under_barrier() {
    use std::sync::Barrier;
    struct BlockingProvider(Barrier);
    impl Provider for BlockingProvider {
        fn id(&self) -> &'static str {
            "apps"
        }
        fn supports_mode(&self, _: &ViewMode) -> bool {
            true
        }
        fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
            if ctx.query == "first" {
                self.0.wait();
                self.0.wait();
            }
            vec![item(&ctx.query, &ctx.query)]
        }
        fn execute(&self, _: &str, _: &str, _: &ExecEnv) -> Result<ExecOutcome> {
            unreachable!()
        }
    }
    let provider = Arc::new(BlockingProvider(Barrier::new(2)));
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let engine = Arc::new(SearchEngine::new(vec![provider.clone()], storage));
    let (tx, rx) = mpsc::channel();
    let worker = QueryWorker::spawn(engine, move |r| tx.send(r).unwrap());
    worker.submit("first", ViewMode::Root);
    provider.0.wait();
    worker.submit("second", ViewMode::Root);
    let latest = worker.submit("third", ViewMode::Root);
    provider.0.wait();
    let result = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(result.generation, latest);
    assert_eq!(result.results[0].id, "third");
}

#[test]
fn acronym_prefix_priority_and_frecency_top_50() {
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let prov = Arc::new(StaticProvider {
        id: "apps",
        mode: ViewMode::Root,
        abort_check: false,
        items: vec![
            item("app:vsc", "Visual Studio Code"),
            item("app:wt", "Windows Terminal"),
            item("app:other", "Very Slow Converter Utility"),
            item("app:vivaldi", "Vivaldi Browser"),
        ],
    });
    let engine = SearchEngine::new(vec![prov], Arc::clone(&storage));
    assert_eq!(engine.query("vs", ViewMode::Root)[0].id, "app:vsc");
    assert_eq!(engine.query("wt", ViewMode::Root)[0].id, "app:wt");

    let now = 1_700_000_000;
    for _ in 0..8 {
        storage
            .lock()
            .unwrap()
            .record_launch_at("app:55", now - 60)
            .unwrap();
    }
    let items = (0..80)
        .map(|i| item(&format!("app:{i}"), &format!("Tool {i}")))
        .collect();
    let engine2 = SearchEngine::new(
        vec![Arc::new(StaticProvider {
            id: "apps",
            mode: ViewMode::Root,
            items,
            abort_check: false,
        })],
        storage,
    );
    let generation = engine2.next_generation();
    let res = engine2
        .query_with_generation("Tool", ViewMode::Root, generation, now)
        .unwrap();
    assert_eq!((res.len(), res[0].id.as_str()), (MAX_RESULTS, "app:55"));
}

#[test]
fn prefix_routing_atomic_abort_and_worker() {
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let engine = SearchEngine::new(vec![], Arc::clone(&storage));
    assert_eq!(
        engine.route_query("f report.pdf", &ViewMode::Root),
        (ViewMode::Files, "report.pdf".into())
    );
    assert_eq!(
        engine.route_query("'Cargo.toml", &ViewMode::Root),
        (ViewMode::Files, "Cargo.toml".into())
    );
    assert_eq!(
        engine.route_query("cb hello", &ViewMode::Root),
        (ViewMode::Clipboard, "hello".into())
    );
    assert_eq!(
        engine.route_query("ai rust", &ViewMode::Root),
        (ViewMode::AiChat, "rust".into())
    );
    assert_eq!(
        engine.route_query("kill chrome", &ViewMode::Root),
        (ViewMode::KillProcess, "chrome".into())
    );
    assert_eq!(
        engine.route_query("Kill ", &ViewMode::Root),
        (ViewMode::KillProcess, "".into())
    );
    assert_eq!(
        engine.route_query("kp node", &ViewMode::Root),
        (ViewMode::KillProcess, "node".into())
    );
    assert_eq!(
        engine.route_query("sp 今天天气真不错", &ViewMode::Root),
        (ViewMode::SmartPaste, "今天天气真不错".into())
    );
    assert_eq!(
        engine.route_query("SP ", &ViewMode::Root),
        (ViewMode::SmartPaste, "".into())
    );
    assert_eq!(
        engine.route_query("你好", &ViewMode::Root),
        (ViewMode::Root, "你好".into())
    );
    assert_eq!(
        engine.route_query("éé", &ViewMode::Root),
        (ViewMode::Root, "éé".into())
    );

    let stale = Arc::new(StaticProvider {
        id: "apps",
        mode: ViewMode::Root,
        items: vec![item("app:1", "Notepad")],
        abort_check: true,
    });
    let engine2 = SearchEngine::new(vec![stale], Arc::clone(&storage));
    let generation = engine2.next_generation();
    assert!(
        engine2
            .query_with_generation("note", ViewMode::Root, generation, 1_700_000_000)
            .is_none()
    );

    let live = Arc::new(StaticProvider {
        id: "apps",
        mode: ViewMode::Root,
        items: vec![item("app:np", "Notepad")],
        abort_check: false,
    });
    let (tx, rx) = mpsc::channel();
    let worker = QueryWorker::spawn(
        Arc::new(SearchEngine::new(vec![live], storage)),
        move |resp| {
            let _ = tx.send(resp);
        },
    );
    let g = worker.submit("note", ViewMode::Root);
    let resp = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert_eq!(
        (resp.generation, resp.results[0].id.as_str()),
        (g, "app:np")
    );
    assert_eq!(resp.routed_query, None);
}

#[test]
fn preference_callback_runs_unlocked_and_preserves_nested_edits() {
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let engine = SearchEngine::new(vec![], storage);
    engine.update_prefs(|prefs| {
        assert!(engine.prefs.try_read().is_ok());
        engine.update_prefs(|other| other.favorites.push("app:one".into()));
        prefs.root_max_files = 22;
    });
    assert_eq!(engine.prefs().favorites, ["app:one"]);
    assert_eq!(engine.prefs().root_max_files, 22);
}

#[test]
fn disabled_providers_and_file_operator_stripping() {
    assert_eq!(strip_file_operator_tokens("ext:rs !target main"), "main");
    assert_eq!(strip_file_operator_tokens("folder: src"), "src");
    assert_eq!(strip_file_operator_tokens("ext:pdf"), "");

    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let apps = Arc::new(StaticProvider {
        id: "apps",
        mode: ViewMode::Root,
        items: vec![item("app:1", "Alpha")],
        abort_check: false,
    });
    let sys = Arc::new(StaticProvider {
        id: "system_commands",
        mode: ViewMode::Root,
        items: vec![item("sys:settings", "Wincast Settings")],
        abort_check: false,
    });
    let engine = SearchEngine::new(vec![apps, sys], storage);
    engine.update_prefs(|p| {
        p.disabled_providers.insert("apps".into());
        p.disabled_providers.insert("system_commands".into());
    });
    assert!(engine.query("Alpha", ViewMode::Root).is_empty());
    assert_eq!(
        engine.query("Settings", ViewMode::Root)[0].id,
        "sys:settings"
    );
}

#[test]
fn hide_favorites_in_root_only_deduplicates_empty_root_results() {
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let provider = Arc::new(StaticProvider {
        id: "apps",
        mode: ViewMode::Root,
        abort_check: false,
        items: vec![
            item("app:a", "Alpha"),
            item("app:b", "Bravo"),
            item("app:c", "Charlie"),
            item("app:d", "Delta"),
        ],
    });
    let engine = SearchEngine::new(vec![provider], storage);
    engine.update_prefs(|p| p.favorites = vec!["app:c".into(), "app:a".into()]);

    let generation = engine.next_generation();
    let (results, favorite_count, _) = engine
        .query_with_meta("", ViewMode::Root, generation, 1_700_000_000)
        .unwrap();
    assert_eq!(favorite_count, 2);
    let ids: Vec<&str> = results.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["app:c", "app:a", "app:b", "app:d"]);

    engine.update_prefs(|p| p.hide_favorites_in_root = true);

    let generation = engine.next_generation();
    let (results, favorite_count, _) = engine
        .query_with_meta("", ViewMode::Root, generation, 1_700_000_000)
        .unwrap();
    assert_eq!(favorite_count, 0);
    let ids: Vec<&str> = results.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["app:b", "app:d"]);

    let generation = engine.next_generation();
    let (results, favorite_count, _) = engine
        .query_with_meta("charlie", ViewMode::Root, generation, 1_700_000_000)
        .unwrap();
    assert_eq!(favorite_count, 0);
    assert!(results.iter().any(|r| r.id == "app:c"));
}
