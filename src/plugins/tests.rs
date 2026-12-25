use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::*;
use crate::core::engine::SearchEngine;
use crate::core::types::{ExecOutcome, IconSource, PreviewContent, ResultItem, SearchPrefs};
use crate::providers::Provider;

/// First words that already mean something in the search box.
const RESERVED: [&str; 26] = [
    "f",
    "'",
    "cb",
    "ai",
    "sn",
    "ql",
    "wm",
    "w",
    "kill",
    "kp",
    "sp",
    "g",
    "gh",
    "mdn",
    "crates",
    "uuid",
    "guid",
    "pass",
    "password",
    "pw",
    "timestamp",
    "epoch",
    "unix",
    "now",
    "clip",
    "files",
];

/// Plugins whose answer depends on hardware, copied text or programs this PC may lack.
const DEPENDS_ON_PC: [&str; 22] = [
    "battery",
    "bookmarks",
    "brightness",
    "clean-link",
    "count",
    "diff",
    "extract",
    "games",
    "lines",
    "microphone",
    "ocr",
    "plain",
    "projects",
    "recent",
    "replace",
    "ssh",
    "table",
    "volume",
    "wifi",
    "wsl",
    "port",
    "say",
];

fn storage() -> SharedStorage {
    Arc::new(Mutex::new(Storage::open_in_memory().unwrap()))
}

fn all_on() -> PluginSet {
    let mut set = PluginSet::default();
    (0..PLUGINS.len()).for_each(|index| set.insert(index));
    set
}

fn context(query: &str, mode: ViewMode, plugins: PluginSet) -> QueryContext {
    QueryContext {
        raw_query: query.to_owned(),
        query: query.to_owned(),
        mode,
        generation: 1,
        cancel_gen: Arc::new(AtomicU64::new(1)),
        prefs: SearchPrefs {
            plugins,
            ..SearchPrefs::default()
        },
    }
}

fn ask(query: &str, plugins: PluginSet) -> Vec<ResultItem> {
    PluginsProvider::new(storage()).query(&context(query, ViewMode::Root, plugins))
}

fn is_ephemeral(item: &ResultItem) -> bool {
    item.id.starts_with(EPHEMERAL_PREFIX)
}

#[test]
fn shutdown_preview_includes_the_minimum_cancellation_window() {
    let rows = ask("shutdown 5s", all_on());
    for action in ["off_at", "restart_at"] {
        let row = rows.iter().find(|r| r.actions[0].id == action).unwrap();
        assert!(row.id.ends_with(":60"));
        assert!(row.title.ends_with(&datetime::duration_text(60)));
    }
}

#[test]
fn table_is_consistent() {
    assert!(PLUGINS.len() <= PluginSet::CAPACITY);
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let mut triggers = HashSet::new();
    for plugin in PLUGINS {
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        assert!(plugin.id.chars().all(plain), "{}", plugin.id);
        assert!(ids.insert(plugin.id), "{} is used twice", plugin.id);
        assert!(names.insert(plugin.name), "{} is used twice", plugin.name);
        assert!(
            !plugin.about.is_empty() && !plugin.about.ends_with('.'),
            "{}",
            plugin.id
        );
        assert!(!plugin.triggers.is_empty(), "{}", plugin.id);
        for trigger in plugin.triggers {
            assert!(trigger.chars().all(plain), "{trigger}");
            assert!(
                !RESERVED.contains(trigger),
                "{trigger} already has a meaning"
            );
            assert!(triggers.insert(*trigger), "{trigger} calls two plugins");
        }
        let word = plugin.example.split(' ').next().unwrap();
        assert!(plugin.triggers.contains(&word), "{}: {word}", plugin.id);
        if !plugin.slow_actions.is_empty() {
            assert!(plugin.run.is_some(), "{}", plugin.id);
        }
    }
}

#[test]
fn every_plugin_answers_its_own_example() {
    for plugin in PLUGINS {
        if DEPENDS_ON_PC.contains(&plugin.id) {
            continue;
        }
        let rows = ask(plugin.example, all_on());
        let own = format!("{EPHEMERAL_PREFIX}{}:", plugin.id);
        let answers = rows.iter().filter(|row| row.id.starts_with(&own)).count();
        assert!(
            answers > 0,
            "{} did not answer {}",
            plugin.id,
            plugin.example
        );
        let first = rows.iter().max_by_key(|row| row.score).unwrap();
        assert!(
            first.id.starts_with(&own),
            "{} came before {}",
            first.id,
            plugin.id
        );
        assert_ne!(
            first.title, plugin.about,
            "{} only explained itself",
            plugin.id
        );
    }
}

/// Runs every plugin with no argument, which is how a row or a hotkey opens it.
#[test]
fn every_plugin_opens_without_text() {
    let provider = PluginsProvider::new(storage());
    for plugin in PLUGINS {
        let rows = provider.query(&context("", plugin.mode(), all_on()));
        assert!(!rows.is_empty(), "{} opens to an empty list", plugin.id);
        for row in &rows {
            assert!(!row.title.is_empty(), "{} has an untitled row", plugin.id);
            assert!(!row.actions.is_empty(), "{}", plugin.id);
            assert_eq!(plugin_for_item(&row.id).unwrap().id, plugin.id);
        }
    }
}

#[test]
fn an_off_plugin_is_silent_everywhere_but_in_the_list() {
    for (index, plugin) in PLUGINS.iter().enumerate() {
        let mut on = PluginSet::default();
        (0..PLUGINS.len())
            .filter(|other| *other != index)
            .for_each(|other| on.insert(other));
        for query in [plugin.example, plugin.name, plugin.triggers[0]] {
            assert!(
                ask(query, on)
                    .iter()
                    .all(|row| plugin_for_item(&row.id).is_none_or(|owner| owner.id != plugin.id)),
                "{} answered {query} while off",
                plugin.id
            );
        }
        let provider = PluginsProvider::new(storage());
        let own_view = provider.query(&context("x", plugin.mode(), on));
        assert_eq!(own_view.len(), 1);
        assert_eq!(own_view[0].actions[0].id, "toggle_plugin");
    }
    for query in ["base64 hello", "0xff", "2d6", "downloads", "bluetooth"] {
        assert!(ask(query, PluginSet::default()).is_empty(), "{query}");
    }
}

#[test]
fn ordinary_searches_get_no_recognized_answers() {
    for query in [
        "a",
        "chrome",
        "visual studio code",
        "notepad",
        "2+2",
        "100 usd to vnd",
        "10 km in miles",
        "https://example.com/a?b=c",
        r"C:\Windows",
        "report 2025.docx",
        "3d viewer",
        "1password",
        "7-zip",
        "5 minute timer app",
        "what is rust",
        "đà nẵng",
        "日本語",
        "x64dbg",
        "0",
    ] {
        let rows = ask(query, all_on());
        let answered: Vec<_> = rows
            .iter()
            .filter(|row| is_ephemeral(row))
            .map(|row| row.id.as_str())
            .collect();
        assert!(answered.is_empty(), "{query}: {answered:?}");
    }
    for (query, plugin) in [
        ("0xff", "bases"),
        ("2d6", "dice"),
        ("days until christmas", "dates"),
        ("5pm london in tokyo", "world-clock"),
        ("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2ln", "jwt"),
    ] {
        let rows = ask(query, all_on());
        let own = format!("{EPHEMERAL_PREFIX}{plugin}:");
        assert!(rows.iter().any(|row| row.id.starts_with(&own)), "{query}");
    }
}

#[test]
fn stable_ids_resolve_back_to_their_row() {
    let mut entries = 0;
    for query in [
        "downloads",
        "bluetooth",
        "toggle microphone",
        "window opacity",
        "pick a color",
        "hosts",
    ] {
        for row in ask(query, all_on()) {
            if row.id.starts_with(STABLE_PREFIX) {
                let (title, _) = describe(&row.id).expect("a listed row can be described");
                assert_eq!(title, row.title);
                entries += usize::from(row.id.contains('/'));
            }
        }
    }
    assert!(entries >= 8, "only {entries} fixed entries were listed");
    for id in [
        "plugin:nope",
        "plugin:folders/nope",
        "plug:base64:aGk=",
        "app:x",
    ] {
        assert!(describe(id).is_none(), "{id}");
    }
}

#[test]
fn pinned_plugins_and_entries_show_on_the_start_screen() {
    let mut ctx = context("", ViewMode::Root, all_on());
    assert!(PluginsProvider::new(storage()).query(&ctx).is_empty());
    ctx.prefs.favorites = vec![
        "plugin:qr".into(),
        "plugin:folders/downloads".into(),
        "app:x".into(),
    ];
    let rows = PluginsProvider::new(storage()).query(&ctx);
    let ids: Vec<_> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["plugin:qr", "plugin:folders/downloads"]);
}

#[test]
fn actions_copy_paste_fill_and_open_views() {
    let storage = storage();
    let provider = PluginsProvider::new(Arc::clone(&storage));
    let env = ExecEnv::new(0, storage, std::env::temp_dir());
    let row = ask("base64 hello", all_on()).remove(0);
    let run = |id: &str, action: &str| provider.execute(id, action, &env).unwrap();
    assert!(
        matches!(run(&row.id, "copy"), ExecOutcome::CopyAndToast { text, .. } if text == "aGVsbG8=")
    );
    assert!(matches!(run(&row.id, "paste"), ExecOutcome::PasteText(text) if text == "aGVsbG8="));
    assert!(matches!(
        run("plugin:qr", ""),
        ExecOutcome::SwitchMode(ViewMode::Extension { .. })
    ));
    assert!(matches!(
        run("plugin:qr", "plugin_settings"),
        ExecOutcome::OpenSettingsTab(SETTINGS_TAB)
    ));
    assert!(
        matches!(run("plug:qr:qr ", "fill"), ExecOutcome::SwitchModeWithQuery(ViewMode::Root, text) if text == "qr ")
    );
    for (id, action) in [
        ("plug:base64:x", "boom"),
        ("plug:nope:x", "copy"),
        ("plugin:folders/nope", ""),
        ("x", ""),
    ] {
        assert!(provider.execute(id, action, &env).is_err(), "{id} {action}");
    }

    let secret = ask("passphrase 4", all_on()).remove(0);
    let ExecOutcome::CopyAndToast { toast, text } = run(&secret.id, &secret.actions[0].id) else {
        panic!("a passphrase is copied");
    };
    assert_eq!((toast.as_str(), text.split('-').count()), ("Copied", 4));
    let hex: Vec<_> = ask("ids ", all_on())
        .into_iter()
        .filter(|row| row.subtitle.contains("hex digits"))
        .collect();
    assert_eq!(hex.len(), 2);
    for row in hex {
        assert!(
            matches!(run(&row.id, &row.actions[0].id), ExecOutcome::CopyAndToast { toast, .. } if toast == "Copied")
        );
    }
}

#[test]
fn lists_save_toggle_and_delete() {
    let storage = storage();
    let provider = PluginsProvider::new(Arc::clone(&storage));
    let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
    let list = |query: &str| provider.query(&context(query, ViewMode::Root, all_on()));
    let milk = |symbol: &str| ("buy milk".to_owned(), IconSource::Symbol(symbol.into()));
    let first = || {
        let item = list("todo ").remove(0);
        (item.title, item.icon)
    };
    let add = list("todo buy milk").remove(0);
    provider.execute(&add.id, "add_todo", &env).unwrap();
    let saved = list("todo ").remove(0);
    assert_eq!(first(), milk("todo_open"));
    provider.execute(&saved.id, "toggle_todo", &env).unwrap();
    assert_eq!(first(), milk("todo"));
    // A note with the same number must not be reachable through the to-do list.
    provider.execute(&saved.id, "delete_note", &env).unwrap();
    assert_eq!(first(), milk("todo"));
    provider.execute(&saved.id, "clear_done", &env).unwrap();
    assert_eq!(list("todo ")[0].title, "Nothing to do");

    let emoji = list("emoji rocket").remove(0);
    provider.execute(&emoji.id, "use", &env).unwrap();
    assert!(
        list("emoji ")[0].title.starts_with('🚀'),
        "used emoji come first"
    );
}

#[test]
fn disabled_plugins_reject_hotkeys_and_stale_results_but_allow_settings() {
    let storage = storage();
    let provider = Arc::new(PluginsProvider::new(Arc::clone(&storage)));
    let engine = SearchEngine::new(vec![provider], Arc::clone(&storage));
    let env = ExecEnv::new(0, storage, std::env::temp_dir());
    let run = |id, action| engine.execute(PROVIDER_ID, id, action, &env);
    let mut settings = AppSettings::default();
    settings.plugins.insert("folders".into(), false);
    engine.update_prefs(|prefs| prefs.plugins = enabled_set(&settings));
    assert!(run("plugin:folders/downloads", "copy").is_err());
    assert!(run("plug:base64:YQ==", "copy").is_ok());
    settings.plugins_enabled = false;
    engine.update_prefs(|prefs| prefs.plugins = enabled_set(&settings));
    assert!(run("plugin:qr", "").is_err());
    assert!(run("plug:base64:YQ==", "copy").is_err());
    assert!(run("plugin:qr", "plugin_settings").is_ok());
}

#[test]
fn the_engine_ranks_answers_and_never_stores_typed_text() {
    let storage = storage();
    let provider: Arc<dyn Provider> = Arc::new(PluginsProvider::new(Arc::clone(&storage)));
    let engine = SearchEngine::new(vec![provider], Arc::clone(&storage));
    engine.update_prefs(|prefs| prefs.plugins = all_on());
    let rows = engine.query("case hello big world", ViewMode::Root);
    let titles: Vec<_> = rows.iter().take(3).map(|row| row.title.as_str()).collect();
    assert_eq!(
        titles,
        ["helloBigWorld", "HelloBigWorld", "hello_big_world"]
    );
    let rows = engine.query("downloads", ViewMode::Root);
    assert_eq!(rows[0].id, "plugin:folders/downloads");
    let rows = engine.query("", browse_mode());
    assert_eq!(rows.len(), PLUGINS.len());

    let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
    let secret = engine.query("base64 my secret", ViewMode::Root).remove(0);
    engine
        .execute(PROVIDER_ID, &secret.id, "copy", &env)
        .unwrap();
    engine.execute(PROVIDER_ID, "plugin:qr", "", &env).unwrap();
    let used = lock(&storage)
        .all_frecency_scores(crate::core::now_epoch_secs())
        .unwrap();
    assert_eq!(used.keys().collect::<Vec<_>>(), ["plugin:qr"]);
}

#[test]
fn the_users_own_quicklink_keeps_its_word() {
    use crate::providers::quicklinks::QuicklinksSnippetsProvider;
    let storage = storage();
    lock(&storage)
        .upsert_quicklink(&crate::core::types::Quicklink {
            id: "ql:mine".into(),
            keyword: "yt".into(),
            name: "My Videos".into(),
            template: "https://example.com/?q={query}".into(),
        })
        .unwrap();
    let engine = SearchEngine::new(
        vec![
            Arc::new(PluginsProvider::new(Arc::clone(&storage))),
            Arc::new(QuicklinksSnippetsProvider::new(Arc::clone(&storage))),
        ],
        storage,
    );
    engine.update_prefs(|prefs| prefs.plugins = all_on());
    let rows = engine.query("yt cats", ViewMode::Root);
    assert!(rows[0].title.starts_with("My Videos"), "{}", rows[0].title);
    assert!(rows.iter().any(|row| row.title.contains("YouTube")));
    assert!(
        engine.query("wiki cats", ViewMode::Root)[0]
            .title
            .contains("Wikipedia")
    );
}

/// Stands in for installed apps that share their name with a plugin's word.
struct Apps(Vec<ResultItem>);

impl Provider for Apps {
    fn id(&self) -> &'static str {
        "apps"
    }
    fn supports_mode(&self, mode: &ViewMode) -> bool {
        mode.is_root()
    }
    fn query(&self, _: &QueryContext) -> Vec<ResultItem> {
        self.0.clone()
    }
    fn execute(&self, _: &str, _: &str, _: &ExecEnv) -> Result<ExecOutcome> {
        Ok(ExecOutcome::Hide)
    }
}

#[test]
fn installed_apps_come_before_a_bare_plugin_word() {
    let names = [
        "Spotify",
        "Docker Desktop",
        "Weather",
        "Maps",
        "News",
        "Twitch",
        "Calendar",
        "Settings",
        "Clock",
        "Reddit",
        "Stopwatch Pro",
        "Volume Mixer",
        "Paint",
        "Word",
        "Terminal",
    ];
    let apps = names
        .iter()
        .map(|name| ResultItem {
            id: format!("app:{name}"),
            provider_id: "apps",
            title: (*name).into(),
            subtitle: "Application".into(),
            badge: "Application".into(),
            icon: IconSource::None,
            score: 0,
            preview: PreviewContent::None,
            actions: Vec::new(),
            keywords: Vec::new(),
        })
        .collect();
    let storage = storage();
    let engine = SearchEngine::new(
        vec![
            Arc::new(PluginsProvider::new(Arc::clone(&storage))),
            Arc::new(Apps(apps)),
        ],
        storage,
    );
    engine.update_prefs(|prefs| prefs.plugins = all_on());
    for name in names {
        let word = name.split(' ').next().unwrap().to_lowercase();
        let first = engine.query(&word, ViewMode::Root).remove(0);
        assert_eq!(first.id, format!("app:{name}"), "typed {word}");
    }
    // A space after the word asks the plugin, whatever apps are installed.
    let first = engine.query("weather hanoi", ViewMode::Root).remove(0);
    assert_eq!(first.title, "Weather in hanoi");
}

#[test]
fn a_newer_query_cancels_the_search() {
    let ctx = context("base64 hello", ViewMode::Root, all_on());
    ctx.cancel_gen.store(2, Ordering::Relaxed);
    assert!(PluginsProvider::new(storage()).query(&ctx).is_empty());
}

#[test]
fn defaults_and_the_master_switch_decide_what_is_on() {
    let mut settings = AppSettings::default();
    assert_eq!(enabled_set(&settings).len(), PLUGINS.len());
    settings.plugins.insert("qr".into(), false);
    settings.plugins.insert("removed-plugin".into(), true);
    let on = enabled_set(&settings);
    assert_eq!(on.len(), PLUGINS.len() - 1);
    assert!(!on.contains(index_of("qr").unwrap()));
    settings.plugins_enabled = false;
    assert!(enabled_set(&settings).is_empty());
}

#[test]
fn images_and_icons_are_described_not_printed() {
    let row = ask("qr hello", all_on()).remove(0);
    assert!(matches!(row.icon, IconSource::Symbol(ref key) if key == "qr"));
    let PreviewContent::Pixels { ref image, .. } = row.preview else {
        panic!("a QR code has a picture");
    };
    assert!(
        format!("{image:?}").len() < 40,
        "pixels stay out of debug output"
    );
}

/// Prints the cost of one keystroke. Run with `--ignored --nocapture`, in release for real
/// numbers.
#[test]
#[ignore = "timing report"]
fn keystroke_cost() {
    let provider = PluginsProvider::new(storage());
    for (label, on) in [("off", PluginSet::default()), ("on", all_on())] {
        for query in [
            "c",
            "chrome",
            "visual studio",
            "2+2",
            "base64 hello",
            "emoji fire",
            "bluetooth",
        ] {
            let ctx = context(query, ViewMode::Root, on);
            const ROUNDS: u32 = 300;
            let start = Instant::now();
            for _ in 0..ROUNDS {
                std::hint::black_box(provider.query(&ctx));
            }
            let each = start.elapsed() / ROUNDS;
            println!("plugins {label:<3} {query:<14} {each:>10.1?}");
        }
    }
}

/// The plugin guide as Markdown. `docs/PLUGINS.md` must hold exactly this text.
fn guide() -> String {
    use std::fmt::Write;
    let mut text = format!(
        "# Plugins\n\n\
         Wincast has {} small built-in tools. Type a plugin's word in the search box, a space, and \
         what you want. Everything can be turned off in **Settings → Plugins**, one by one, by \
         topic or all at once.\n\n\
         Some plugins recognize input directly, such as `2d6` or `5pm london in tokyo`. \
         Actions that use the internet run only when selected.\n",
        PLUGINS.len()
    );
    for group in Group::ALL {
        let _ = write!(
            text,
            "\n## {}\n\n| Plugin | Words | Example | What it does |\n| :--- | :--- | :--- | :--- |\n",
            group.label()
        );
        for plugin in PLUGINS.iter().filter(|plugin| plugin.group == group) {
            let words: Vec<String> = plugin
                .triggers
                .iter()
                .map(|word| format!("`{word}`"))
                .collect();
            let _ = writeln!(
                text,
                "| {} | {} | `{}` | {} |",
                plugin.name,
                words.join(" "),
                plugin.example.replace('|', "\\|"),
                plugin.about
            );
        }
    }
    text
}

/// Set `WINCAST_UPDATE_DOCS=1` to rewrite the guide after changing the table.
#[test]
fn the_guide_lists_every_plugin() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/PLUGINS.md");
    let expected = guide();
    if std::env::var_os("WINCAST_UPDATE_DOCS").is_some() {
        std::fs::write(path, &expected).unwrap();
    }
    let saved = std::fs::read_to_string(path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        saved == expected,
        "docs/PLUGINS.md is out of date; run the tests once with WINCAST_UPDATE_DOCS=1"
    );
}

/// Runs what depends on this PC or the internet and prints the outcome without personal
/// values. `cargo test live_check -- --ignored --nocapture`
#[test]
#[ignore = "uses this PC's hardware and the internet"]
fn live_check() {
    let storage = storage();
    let provider = PluginsProvider::new(Arc::clone(&storage));
    let env = ExecEnv::new(0, Arc::clone(&storage), std::env::temp_dir());
    for query in [
        "vol",
        "mic",
        "bright",
        "battery",
        "disk",
        "sysinfo",
        "wifi",
        "ip",
        "port",
        "recent",
        "proj",
        "bm",
        "ssh",
        "wsl",
        "game",
        "env",
        "powerplan",
    ] {
        let start = Instant::now();
        let rows = provider.query(&context(query, ViewMode::Root, all_on()));
        let took = start.elapsed();
        let answers = rows.iter().filter(|row| is_ephemeral(row)).count();
        let private = [
            "wifi", "ip", "recent", "proj", "bm", "ssh", "env", "sysinfo", "game",
        ];
        let shown = if private.contains(&query) {
            "(hidden)"
        } else {
            &rows[0].title
        };
        println!(
            "{query:<10} {answers:>4} rows {took:>9.1?}  {shown} | {}",
            rows[0].actions[0].title
        );
    }
    for (query, action) in [
        ("weather hanoi", "weather"),
        ("define serendipity", "define"),
        ("dns example.com", "dns"),
        ("ping 1.1.1.1", "ping"),
        ("ip", "public_ip"),
    ] {
        let rows = provider.query(&context(query, ViewMode::Root, all_on()));
        let row = rows.iter().find(|row| row.actions[0].id == action).unwrap();
        let start = Instant::now();
        let outcome = provider.execute(&row.id, action, &env);
        let took = start.elapsed();
        match outcome {
            Ok(ExecOutcome::ShowPreview(PreviewContent::Rich { title, text, .. })) => {
                println!("{action:<10} ok {took:>9.1?}  {title}\n{text}\n");
            }
            Ok(_) => println!("{action:<10} ok {took:>9.1?}"),
            Err(err) => println!("{action:<10} FAILED {took:>9.1?}  {err}"),
        }
    }
}
