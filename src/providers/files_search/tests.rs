use super::search::*;
use super::shell::check_trash_result;
use super::*;
use crate::core::types::{FileFilter, PreviewContent};
use crate::indexer::arena::FileHit;
use directories::UserDirs;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use crate::core::types::SearchPrefs;

#[test]
fn shorten_home_path_handles_non_ascii_without_panicking() {
    for path in [r"C:\Users\日本語\Documents\report.txt", r"C:\Users\日本語"] {
        assert!(!shorten_home_path(path).is_empty());
    }

    if let Some(user_dirs) = UserDirs::new() {
        let home = user_dirs.home_dir().to_string_lossy();
        let home_trim = home.trim_end_matches('\\');
        if !home_trim.is_empty() {
            let boundary_path = format!("{}日\\file.txt", "a".repeat(home_trim.len() - 1));
            assert_eq!(shorten_home_path(&boundary_path), boundary_path.as_str());
        }
    }
}

#[test]
fn provider_queries_native_index_filters_scopes_and_resolves_lazy_preview() {
    let base = std::env::temp_dir().join(format!("wincast_fsprov_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let root = base.join("tree");
    let src_dir = root.join("src");
    let docs_dir = root.join("docs");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&docs_dir).unwrap();
    std::fs::write(
        src_dir.join("engine.rs"),
        "pub fn run() {\n    println!(\"ok\");\n}\n",
    )
    .unwrap();
    std::fs::write(docs_dir.join("engine.md"), "# Engine docs").unwrap();

    let mgr = Arc::new(FileIndexManager::start_for_roots(
        base.join("idx.bin"),
        vec![root.clone()],
    ));
    let provider = FilesSearchProvider::new(Arc::clone(&mgr));

    let ctx = QueryContext {
        raw_query: "engine".into(),
        query: "engine".into(),
        mode: ViewMode::Files,
        generation: 1,
        cancel_gen: Arc::new(AtomicU64::new(1)),
        prefs: SearchPrefs {
            file_filter: FileFilter::Code,
            folder_scope: Some(src_dir.clone()),
            ..SearchPrefs::default()
        },
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut results = Vec::new();
    while Instant::now() < deadline {
        results = provider.query(&ctx);
        if results.iter().any(|r| r.title == "engine.rs") {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }

    assert!(
        results
            .iter()
            .any(|r| r.title == "engine.rs" && r.badge == "RS")
    );
    assert!(!results.iter().any(|r| r.title == "engine.md"));
    assert_eq!(results[0].preview, PreviewContent::None);

    // Lazy preview produces Rich code preview + structured metadata
    let preview = resolve_file_preview(&results[0].id);
    match preview {
        PreviewContent::Rich {
            title,
            text,
            is_code,
            meta,
            ..
        } => {
            assert_eq!(title, "engine.rs");
            assert!(is_code);
            assert!(text.contains("pub fn run()"));
            assert!(
                meta.iter()
                    .any(|m| m.label == "Name" && m.value == "engine.rs")
            );
            assert!(meta.iter().any(|m| m.label == "Size"));
        }
        other => panic!("expected Rich preview, got {other:?}"),
    }

    // Root inline files respect root_include_files and never attach previews
    let root_ctx = QueryContext {
        raw_query: "engine".into(),
        query: "engine".into(),
        mode: ViewMode::Root,
        generation: 1,
        cancel_gen: Arc::new(AtomicU64::new(1)),
        prefs: SearchPrefs::default(),
    };
    let root_hits = provider.query(&root_ctx);
    assert!(root_hits.iter().any(|r| r.title == "engine.rs"));
    assert!(root_hits.iter().all(|r| r.preview == PreviewContent::None));

    let root_disabled = QueryContext {
        prefs: SearchPrefs {
            root_include_files: false,
            ..SearchPrefs::default()
        },
        ..root_ctx
    };
    assert!(provider.query(&root_disabled).is_empty());

    // Files empty state has no index maintenance rows
    let home_ctx = QueryContext {
        raw_query: String::new(),
        query: String::new(),
        mode: ViewMode::Files,
        generation: 1,
        cancel_gen: Arc::new(AtomicU64::new(1)),
        prefs: SearchPrefs::default(),
    };
    let home = provider.query(&home_ctx);
    assert!(!home.iter().any(|r| r.id == "files:action:rebuild"));
    assert!(!home.iter().any(|r| r.id == "files:action:enable_ntfs"));

    mgr.shutdown();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn scope_is_case_insensitive_and_excludes_sibling_prefixes() {
    let prefix = normalize_dir_prefix(r"C:\Docs");
    let matches = |path: &str| {
        matches_scope_and_filter(
            &FileHit {
                name: "one.txt".into(),
                path: path.into(),
                is_dir: false,
                score: 0,
            },
            Some(&prefix),
            FileFilter::All,
        )
    };
    assert!(matches(r"c:\DOCS\sub\one.txt"));
    assert!(!matches(r"C:\DocsOld\one.txt"));
}

#[test]
fn directory_listing_is_cancellable_bounded_and_folders_first() {
    let dir = std::env::temp_dir().join(format!(
        "wincast_listing_{}",
        crate::providers::utilities::generate_uuid_v4()
    ));
    std::fs::create_dir(&dir).unwrap();
    for i in 0..=MAX_RESULTS {
        std::fs::write(dir.join(format!("a{i:02}.txt")), b"a\0b").unwrap();
    }
    std::fs::create_dir(dir.join("z")).unwrap();
    let checks = std::cell::Cell::new(0);
    assert!(
        list_directory_items(&dir, FileFilter::All, || {
            checks.set(checks.get() + 1);
            checks.get() == 3
        })
        .is_empty()
    );
    assert_eq!(checks.get(), 3);
    let items = list_directory_items(&dir, FileFilter::All, || false);
    assert_eq!(items.len(), MAX_RESULTS);
    assert_eq!(items[0].title, "z");
    assert_eq!(items[1].title, "a00.txt");
    assert_eq!(
        items.last().unwrap().title,
        format!("a{:02}.txt", MAX_RESULTS - 2)
    );
    assert!(matches!(resolve_file_preview(&items[1].id),
        PreviewContent::Rich { text, is_code: false, .. } if text.is_empty()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn aborted_shell_operation_is_not_a_successful_trash() {
    let path = Path::new("example.txt");
    assert!(check_trash_result(path, 0, false).is_ok());
    assert!(
        check_trash_result(path, 0, true)
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    assert!(check_trash_result(path, 5, false).is_err());
}

#[test]
fn index_constraints_apply_before_the_candidate_limit() {
    use crate::indexer::query::{KindFilter, ParsedQuery};
    let scope = normalize_dir_prefix("C:/My Docs");
    let query = index_query("main", Some(&scope), FileFilter::Code);
    let parsed = ParsedQuery::parse(&query);
    assert!(parsed.matches_path(r"c:\my docs\src\main.rs"));
    assert!(!parsed.matches_path(r"c:\my docs old\main.rs"));
    assert!(parsed.extensions.iter().any(|(_, ext)| ext == "rs"));
    assert!(!parsed.extensions.iter().any(|(_, ext)| ext == "jpg"));
    let explicit = index_query("ext:ts main", None, FileFilter::Code);
    assert_eq!(explicit, "ext:ts main");
    let folders = index_query("main", None, FileFilter::Folders);
    assert_eq!(ParsedQuery::parse(&folders).kind, KindFilter::FoldersOnly);
}

#[test]
fn scoped_code_match_survives_more_than_1500_higher_ranked_hits() {
    use crate::indexer::arena::FileArena;
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\Projects", 1, None);
    let inside = arena.add_child(root, "Work tree", true, 1, None, false);
    let other = arena.add_child(root, "Work tree backup", true, 1, None, false);
    for i in 0..1600 {
        arena.add_child(other, &format!("engine{i}.rs"), false, 1, None, false);
        arena.add_child(inside, &format!("engine{i}.txt"), false, 1, None, false);
    }
    let name = "different_engine_implementation.rs";
    arena.add_child(inside, name, false, 1, None, false);
    assert!(
        !arena
            .search("engine", 1500, || false)
            .iter()
            .any(|h| h.name == name)
    );
    let scope = normalize_dir_prefix(r"C:\Projects\Work tree");
    let query = index_query("engine", Some(&scope), FileFilter::Code);
    let hits = arena.search(&query, MAX_RESULTS, || false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, name);
}
