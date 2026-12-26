use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use windows::Win32::Storage::FileSystem::{FILE_ACTION_ADDED, FILE_ACTION_REMOVED};

use super::*;
use crate::indexer::arena::FileArena;

#[test]
fn parses_file_notify_information_chain() {
    let mut buf = Vec::new();
    let name1: Vec<u16> = r"src\new.rs".encode_utf16().collect();
    let entry1_size = (12 + name1.len() * 2 + 3) & !3;
    buf.extend_from_slice(&(entry1_size as u32).to_le_bytes());
    buf.extend_from_slice(&FILE_ACTION_ADDED.0.to_le_bytes());
    buf.extend_from_slice(&((name1.len() * 2) as u32).to_le_bytes());
    for u in &name1 {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf.resize(entry1_size, 0);

    let name2: Vec<u16> = r"old.txt".encode_utf16().collect();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&FILE_ACTION_REMOVED.0.to_le_bytes());
    buf.extend_from_slice(&((name2.len() * 2) as u32).to_le_bytes());
    for u in &name2 {
        buf.extend_from_slice(&u.to_le_bytes());
    }

    let events = parse_notify_buffer(&buf);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], (FILE_ACTION_ADDED.0, r"src\new.rs".to_string()));
    assert_eq!(events[1], (FILE_ACTION_REMOVED.0, "old.txt".to_string()));
}

#[test]
fn walks_real_temp_directory_tree_fast() {
    let root = std::env::temp_dir().join(format!("wincast_walk_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("alpha\\nested")).unwrap();
    std::fs::create_dir_all(root.join("node_modules\\pkg")).unwrap();
    std::fs::write(root.join("alpha\\nested\\demo.rs"), "fn main() {}").unwrap();
    std::fs::write(root.join("node_modules\\pkg\\skip.js"), "").unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let prog = Arc::new(AtomicUsize::new(0));
    let arena = walk_roots_parallel(std::slice::from_ref(&root), &stop, &prog);
    let _ = std::fs::remove_dir_all(&root);

    let hits = arena.search("demo.rs", 10, || false);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].path.ends_with(r"alpha\nested\demo.rs"));
    assert!(arena.search("skip.js", 10, || false).is_empty());
}

#[test]
fn roots_inside_other_roots_are_walked_once() {
    let outer = std::env::temp_dir().join(format!("wincast_walk_in_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outer);
    // A root may sit in a folder that is skipped otherwise.
    let inner = outer.join("plain\\inner");
    let hidden = outer.join("node_modules\\wanted");
    std::fs::create_dir_all(inner.join("deep")).unwrap();
    std::fs::create_dir_all(&hidden).unwrap();
    std::fs::write(outer.join("top.txt"), "").unwrap();
    std::fs::write(inner.join("deep\\once.txt"), "").unwrap();
    std::fs::write(hidden.join("found.txt"), "").unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let prog = Arc::new(AtomicUsize::new(0));
    let roots = [outer.clone(), inner.clone(), hidden.clone(), inner.clone()];
    let mut arena = walk_roots_parallel(&roots, &stop, &prog);
    let path_of = |arena: &FileArena, name: &str| {
        let hits = arena.search(name, 10, || false);
        assert_eq!(hits.len(), 1, "{name}: {hits:?}");
        hits[0].path.clone()
    };
    for (name, path) in [
        ("top.txt", outer.join("top.txt")),
        ("once.txt", inner.join("deep\\once.txt")),
        ("found.txt", hidden.join("found.txt")),
    ] {
        assert_eq!(path_of(&arena, name), path.to_string_lossy());
    }
    // Both roots report a change inside the inner one.
    let added = inner.join("deep\\new.txt");
    for _ in 0..2 {
        assert!(arena.upsert_by_path(&added.to_string_lossy(), false, 0));
    }
    assert_eq!(path_of(&arena, "new.txt"), added.to_string_lossy());
    std::fs::remove_dir_all(&outer).unwrap();
}

#[test]
fn stopping_a_walk_ends_it_at_once() {
    let stop = Arc::new(AtomicBool::new(true));
    let prog = Arc::new(AtomicUsize::new(0));
    let arena = walk_roots_parallel(&[std::env::temp_dir()], &stop, &prog);
    assert!(arena.alive_count() <= 1);
}

#[test]
fn custom_extra_excludes_skip_matching_directories() {
    let root = std::env::temp_dir().join(format!("wincast_walk_ex_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("keep_dir")).unwrap();
    std::fs::create_dir_all(root.join("vendor_cache")).unwrap();
    std::fs::write(root.join("keep_dir\\ok.txt"), "ok").unwrap();
    std::fs::write(root.join("vendor_cache\\hidden.txt"), "skip").unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let prog = Arc::new(AtomicUsize::new(0));
    let excludes = vec!["Vendor_Cache".to_string()];
    let arena = walk_roots_parallel_with_excludes(
        std::slice::from_ref(&root),
        &excludes,
        &stop,
        &prog,
        WalkPace::Background,
    );
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(arena.search("ok.txt", 10, || false).len(), 1);
    assert!(arena.search("hidden.txt", 10, || false).is_empty());
}
