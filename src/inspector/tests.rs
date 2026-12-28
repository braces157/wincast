use std::sync::{Arc, Mutex, RwLock, atomic::AtomicU64};

use crate::core::storage::Storage;
use crate::core::types::{ActionItem, ClipboardEntry, ClipboardFilter, QueryContext, ViewMode};
use crate::extensions::ai_chat::{AiBackend, AiConfig};
use crate::providers::apps::{AppEntry, AppLaunchTarget};
use crate::providers::{Provider, smart_paste};

use super::dock::dock_candidates;
use super::*;

fn item(provider_id: &'static str, title: &str, preview: PreviewContent) -> ResultItem {
    ResultItem {
        id: format!("{provider_id}:1"),
        provider_id,
        title: title.into(),
        subtitle: "detail".into(),
        badge: String::new(),
        icon: IconSource::None,
        score: 0,
        preview,
        actions: vec![],
        keywords: vec![],
    }
}

fn rich(text: &str, rows: &[(&str, &str)]) -> PreviewContent {
    PreviewContent::Rich {
        title: "Preview".into(),
        text: text.into(),
        is_code: true,
        image_path: None,
        meta: rows
            .iter()
            .map(|&(k, v)| PreviewMetaRow::new(k, v))
            .collect(),
    }
}

fn app(id: &str) -> AppEntry {
    AppEntry {
        id: id.into(),
        name: "Example App".into(),
        subtitle: String::new(),
        target: AppLaunchTarget::AppsFolderAumid("Store!Example".into()),
        can_run_as_admin: false,
        keywords: vec![],
    }
}

fn actions(snap: &InspectorSnapshot) -> Vec<&str> {
    snap.chips
        .iter()
        .map(|chip| match chip.action {
            ChipAction::Action(id) => id,
            _ => panic!("unexpected chip {chip:?}"),
        })
        .collect()
}

#[test]
fn dock_preserves_starter_order_target_ids_and_slot_hints() {
    let starters = dock_candidates(&[], |_| None, |_| None);
    assert_eq!(
        starters.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        [
            "mode:ai_chat",
            "mode:files",
            "mode:clipboard",
            "mode:window_mgr",
            "sys:settings"
        ]
    );
    assert_eq!(
        starters
            .iter()
            .map(|c| c.slot_hint.as_str())
            .collect::<Vec<_>>(),
        ["Alt 1", "Alt 2", "Alt 3", "Alt 4", "Alt 5"]
    );
    let favorites = ["missing", "apps:1", "mode:files"].map(String::from);
    let rows = dock_candidates(
        &favorites,
        |id| (id == "apps:1").then(|| app(id)),
        |_| None,
    );
    assert_eq!(
        rows.iter()
            .map(|c| c.slot_hint.as_str())
            .collect::<Vec<_>>(),
        ["Alt 1", "Alt 2"]
    );
    assert!(
        matches!(&rows[0].icon_source, IconSource::ShellPath(p) if p == r"shell:AppsFolder\Store!Example")
    );
    assert_eq!(
        rows.into_iter()
            .map(DockCandidate::into_launch_target)
            .collect::<Vec<_>>(),
        [
            ("apps:1".into(), "apps"),
            ("mode:files".into(), "system_commands")
        ]
    );
    let full = [
        "apps:1",
        "sys:lock",
        "sys:sleep",
        "sys:task_manager",
        "mode:snippets",
        "mode:quicklinks",
        "mode:kill_process",
        "sys:settings",
        "wm:left_half",
        "quicklink:docs",
        "snippet:gh",
    ]
    .map(String::from);
    let rows = dock_candidates(
        &full,
        |id| id.starts_with("apps:").then(|| app(id)),
        |id| match id {
            "quicklink:docs" => Some(("Docs".into(), "quicklinks")),
            "snippet:gh" => Some(("Signature".into(), "snippets")),
            _ => None,
        },
    );
    assert_eq!(
        rows.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        full.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(
        rows.iter()
            .map(|c| c.slot_hint.as_str())
            .collect::<Vec<_>>(),
        [
            "Alt 1", "Alt 2", "Alt 3", "Alt 4", "Alt 5", "Alt 6", "Alt 7", "Alt 8", "Alt 9", "",
            ""
        ]
    );
    let by_id = |id: &str| rows.iter().find(|c| c.id == id).unwrap();
    assert_eq!(by_id("wm:left_half").provider_id, "window_commands");
    assert_eq!(by_id("wm:left_half").title, "Left Half");
    assert!(
        matches!(&by_id("wm:left_half").icon_source, IconSource::Symbol(s) if s == "snap_left")
    );
    assert_eq!(by_id("sys:sleep").provider_id, "system_commands");
    assert_eq!(by_id("sys:sleep").title, "Sleep");
    assert_eq!(by_id("sys:task_manager").title, "Task Mgr");
    assert_eq!(by_id("mode:kill_process").title, "Kill Process");
    assert_eq!(by_id("quicklink:docs").provider_id, "quicklinks");
    assert!(
        matches!(&by_id("quicklink:docs").icon_source, IconSource::Symbol(s) if s == "quicklinks")
    );
    assert_eq!(by_id("snippet:gh").provider_id, "quicklinks");
    assert_eq!(by_id("snippet:gh").title, "Signature");
    assert!(
        matches!(&by_id("snippet:gh").icon_source, IconSource::Symbol(s) if s == "snippets")
    );
}

#[test]
fn application_snapshot_shows_usage_alias_favorite_and_available_actions() {
    let mut result = item("apps", "Example", PreviewContent::None);
    result.actions.push(ActionItem::new("reveal", "Show", ""));
    let storage = Storage::open_in_memory().unwrap();
    storage.record_launch(&result.id).unwrap();
    let mut settings = AppSettings::default();
    settings.aliases.insert(result.id.clone(), "ex".into());
    settings.favorites.push(result.id.clone());
    let snap = build_app_inspector(
        &Mutex::new(storage),
        Some(app(&result.id)),
        &result,
        &settings,
    );
    assert_eq!(snap.eyebrow, "Application");
    assert_eq!(snap.stats[0].0, "1×");
    assert_eq!(snap.stats[2].0, "—");
    assert_eq!(
        snap.meta
            .iter()
            .map(|r| (r.label.as_str(), r.value.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Kind", "Microsoft Store"),
            ("App ID", "Store!Example"),
            ("Alias", "ex"),
            ("Pinned", "In Favorites")
        ]
    );
    assert_eq!(actions(&snap), ["open", "reveal"]);
}

#[test]
fn poisoned_storage_still_provides_launch_stats_and_rates() {
    let storage = Mutex::new(Storage::open_in_memory().unwrap());
    let app = item("apps", "Example", PreviewContent::None);
    let _ = std::panic::catch_unwind(|| {
        let db = storage.lock().unwrap();
        db.record_launch(&app.id).unwrap();
        db.upsert_currency_rates_batch(&[("EUR", 0.5)], 0).unwrap();
        panic!("poison the test mutex");
    });
    assert!(storage.is_poisoned());
    let snap = build_app_inspector(&storage, None, &app, &AppSettings::default());
    assert_eq!(snap.stats[0].0, "1×");
    let calc = item("calculator", "1 EUR", PreviewContent::None);
    assert_eq!(
        build_calculator_inspector(&storage, &calc).meta[0].value,
        "2.00"
    );
}

#[test]
fn files_prefer_embedded_preview_and_load_missing_content() {
    let mut result = item("files", "a.rs", rich("fn main() {}", &[("Size", "12 B")]));
    let snap = build_file_inspector(&result, || panic!("unexpected file read"));
    assert_eq!(snap.title, "Preview");
    assert_eq!(snap.text, "fn main() {}");
    assert!(snap.copyable && snap.is_code);
    assert_eq!(snap.meta[0].value, "12 B");
    result.preview = PreviewContent::None;
    let snap = build_file_inspector(&result, || PreviewContent::ImagePath("a.png".into()));
    assert_eq!(snap.image_path, Some("a.png".into()));
    assert!(!snap.copyable);
    let snap = build_file_inspector(&result, || PreviewContent::None);
    assert_eq!(snap.icon_key, "file");
    assert_eq!(snap.meta[1].value, result.subtitle);
}

#[test]
fn calculator_preserves_raw_copy_text_numeric_breakdown_and_cached_rates() {
    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_currency_rates_batch(&[("EUR", 0.5), ("JPY", 150.0)], 0)
        .unwrap();
    let storage = Mutex::new(storage);
    let calculate = |title| {
        build_calculator_inspector(&storage, &item("calculator", title, PreviewContent::None))
    };
    let number = calculate("4096");
    assert_eq!(number.big_value, "4,096");
    assert_eq!(number.text, "4096");
    assert!(number.copyable);
    assert_eq!(number.meta[0].value, "0x1000");
    assert_eq!(number.meta[1].value, "1000000000000");
    assert_eq!(actions(&number), ["copy", "paste"]);
    let currency = calculate("1000 EUR");
    assert_eq!(currency.eyebrow, "Currency");
    assert_eq!(currency.big_value, "1,000 EUR");
    assert_eq!(
        currency
            .meta
            .iter()
            .map(|r| r.value.as_str())
            .collect::<Vec<_>>(),
        ["2,000.00", "300,000", "Cached FX rates"]
    );
    assert_eq!(actions(&currency), ["copy", "paste"]);
}

#[test]
fn smart_paste_uses_provider_preview_and_keeps_full_translation_input() {
    let provider = smart_paste::SmartPasteProvider::new(Arc::new(RwLock::new(
        AiConfig::for_backend(AiBackend::Ollama),
    )));
    let query = "試".repeat(2049);
    let results = provider.query(&QueryContext {
        raw_query: format!("sp {query}"),
        query: query.clone(),
        mode: ViewMode::SmartPaste,
        generation: 1,
        cancel_gen: Arc::new(AtomicU64::new(1)),
        prefs: Default::default(),
    });
    let preview =
        |id: &str| build_smart_paste_inspector(results.iter().find(|i| i.id == id).unwrap());
    let fast = preview(smart_paste::ITEM_TRANSLATE_FAST);
    assert_eq!(fast.text, query);
    assert!(fast.loading && fast.is_hero_text && !fast.copyable);
    assert_eq!(actions(&fast), ["paste", "copy"]);
    let clean = preview(smart_paste::ITEM_CLEAN_TEXT);
    assert_eq!(clean.eyebrow, "Smart Paste · Offline");
    assert!(clean.copyable && !clean.loading);
    assert!(clean.text.ends_with('…'));
    assert_eq!(
        preview(smart_paste::ITEM_TRANSLATE_AI).eyebrow,
        "Smart Paste · AI"
    );
}

#[test]
fn kill_process_promotes_stats_and_preserves_group_actions() {
    let mut result = item(
        "kill_process",
        "Editor",
        rich(
            "Active document",
            &[
                ("Memory", "80 MB"),
                ("Path", "editor.exe"),
                ("Processes", "3"),
                ("PID", "42"),
            ],
        ),
    );
    result.actions = ["kill", "kill_single", "kill_all", "reveal"]
        .map(|id| ActionItem::new(id, id, ""))
        .into();
    let snap = build_process_inspector(&result);
    assert_eq!(snap.text, "Active document");
    assert_eq!(
        snap.stats
            .iter()
            .map(|(v, _)| v.as_str())
            .collect::<Vec<_>>(),
        ["80 MB", "3", "42"]
    );
    assert_eq!(snap.meta.len(), 1);
    assert_eq!(snap.meta[0].value, "editor.exe");
    assert_eq!(
        actions(&snap),
        ["kill", "kill_all", "kill_single", "copy_pid", "reveal"]
    );
}

fn clip(kind: &str, text: &str) -> ClipboardEntry {
    ClipboardEntry {
        id: 1,
        hash: "h".into(),
        kind: kind.into(),
        text_content: Some(text.into()),
        image_path: None,
        preview_text: text.into(),
        pinned: false,
        created_at: 0,
        last_copied_at: 0,
        source_app: None,
    }
}

#[test]
fn classifies_clipboard_entries_into_filters() {
    assert_eq!(
        classify_clipboard_entry(&clip("image", "img")),
        ClipboardFilter::Images
    );
    assert_eq!(
        classify_clipboard_entry(&clip("files", r"C:\a.txt")),
        ClipboardFilter::Files
    );
    assert_eq!(
        classify_clipboard_entry(&clip("text", "#60CDFF")),
        ClipboardFilter::Colors
    );
    assert_eq!(
        classify_clipboard_entry(&clip("text", "rgb(96, 205, 255)")),
        ClipboardFilter::Colors
    );
    assert_eq!(
        classify_clipboard_entry(&clip("text", "https://github.com/braces157/wincast")),
        ClipboardFilter::Links
    );
    assert_eq!(
        classify_clipboard_entry(&clip("text", "hello world")),
        ClipboardFilter::Text
    );
    assert_eq!(ClipboardFilter::All.cycle(true), ClipboardFilter::Text);
    assert_eq!(ClipboardFilter::Links.cycle(true), ClipboardFilter::Files);
    assert_eq!(ClipboardFilter::Files.cycle(true), ClipboardFilter::All);
    assert_eq!(ClipboardFilter::All.cycle(false), ClipboardFilter::Files);
}

#[test]
fn builds_context_aware_clipboard_inspector_chips() {
    let mk_item =
        |preview: PreviewContent, icon: IconSource, badge: &str, pinned: bool| ResultItem {
            id: "clip:1".into(),
            provider_id: "clipboard",
            title: "sample".into(),
            subtitle: "Code · just now".into(),
            badge: badge.into(),
            icon,
            score: 1000,
            preview,
            actions: vec![ActionItem::new(
                "pin",
                if pinned { "Unpin" } else { "Pin" },
                "Ctrl+Shift+P",
            )],
            keywords: Vec::new(),
        };

    let link = build_clipboard_inspector(&mk_item(
        PreviewContent::Text("https://example.com".into()),
        IconSource::Symbol("quicklinks".into()),
        "Link",
        false,
    ));
    assert_eq!(link.eyebrow, "Copied Link");
    assert_eq!(link.text, "https://example.com");
    assert!(
        link.chips
            .contains(&PreviewChip::action("Open Link", "open_link"))
    );
    assert!(link.chips.contains(&PreviewChip::action("Pin", "pin")));
    assert!(
        link.chips
            .contains(&PreviewChip::action("Delete", "delete"))
    );

    let color = build_clipboard_inspector(&mk_item(
        PreviewContent::Text("#60CDFF".into()),
        IconSource::Symbol("theme".into()),
        "Color",
        true,
    ));
    assert_eq!(color.swatch_rgb, Some((96, 205, 255)));
    assert_eq!(color.text, "#60CDFF");
    assert_eq!(
        color.chips[0],
        PreviewChip::new("Copy HEX", ChipAction::Copy("#60CDFF".into()))
    );
    assert_eq!(
        color.chips[1],
        PreviewChip::new("Copy RGB", ChipAction::Copy("rgb(96, 205, 255)".into()))
    );
    assert_eq!(color.chips[2].label, "Copy HSL");
    assert!(matches!(&color.chips[2].action, ChipAction::Copy(hsl) if hsl.starts_with("hsl(")));
    assert!(color.chips.contains(&PreviewChip::action("Unpin", "pin")));

    let img = build_clipboard_inspector(&mk_item(
        PreviewContent::ImagePath(PathBuf::from("a.png")),
        IconSource::PngPath(PathBuf::from("a.png")),
        "Image",
        false,
    ));
    assert_eq!(img.image_path, Some("a.png".into()));
    let missing = build_clipboard_inspector(&mk_item(
        PreviewContent::ImagePath(PathBuf::new()),
        IconSource::None,
        "Image",
        false,
    ));
    assert!(missing.image_path.is_none());
    assert_eq!(missing.meta[0].value, "PNG Image (Missing)");
    assert!(!actions(&missing).contains(&"open_image"));
    assert!(
        img.chips
            .contains(&PreviewChip::action("Open Image", "open_image"))
    );

    let text = build_clipboard_inspector(&mk_item(
        PreviewContent::Text("hello\nworld".into()),
        IconSource::Symbol("clipboard".into()),
        "Text",
        false,
    ));
    assert!(
        text.chips
            .contains(&PreviewChip::action("Paste Plain", "paste_trimmed"))
    );
}

#[test]
fn detects_code() {
    assert!(looks_like_code("cargo build --release"));
    assert!(!looks_like_code("Meeting moved to 3pm"));
}

#[test]
fn formats_relative_age_counts_numbers_and_ai_blocks() {
    assert_eq!(format_relative_age(10), "just now");
    assert_eq!(format_relative_age(180), "3m ago");
    assert_eq!(format_relative_age(7200), "2h ago");
    assert_eq!(format_relative_age(172_800), "2d ago");
    assert_eq!(format_count_compact(412880), "412,880");
    assert_eq!(format_value_with_commas("2541000 VND"), "2,541,000 VND");
    assert_eq!(format_number_commas("-12500.50"), "-12,500.50");
    let blocks = parse_ai_markdown_blocks("Run this:\n```ps1\nGet-Process\n```\nDone.");
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0], ("Run this:".into(), false));
    assert_eq!(blocks[1], ("Get-Process".into(), true));
    assert_eq!(blocks[2], ("Done.".into(), false));
}

#[test]
fn truncates_long_dock_titles_cleanly() {
    assert_eq!(truncate_dock_title("Antigravity"), "Antigravity");
    assert_eq!(truncate_dock_title("Windows Terminal"), "Windows Terminal");
    assert_eq!(
        truncate_dock_title("Discord Phoenix (Development)"),
        "Discord Phoenix…"
    );
    assert_eq!(truncate_dock_title("Some Long App (Dev)"), "Some Long App…");
    assert_eq!(truncate_dock_title("  Files  "), "Files");
}
