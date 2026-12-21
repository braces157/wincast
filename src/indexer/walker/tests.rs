use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use windows::Win32::Storage::FileSystem::{FILE_ACTION_ADDED, FILE_ACTION_REMOVED};

use super::*;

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
    let arena =
        walk_roots_parallel_with_excludes(std::slice::from_ref(&root), &excludes, &stop, &prog);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(arena.search("ok.txt", 10, || false).len(), 1);
    assert!(arena.search("hidden.txt", 10, || false).is_empty());
}
