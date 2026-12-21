use super::{
    search::PARALLEL_SEARCH_THRESHOLD,
    snapshot::{SNAPSHOT_MAGIC, SNAPSHOT_VERSION, snapshot_temp_path},
};
use crate::indexer::query::{ParsedQuery, hash_ext_raw};
use std::cmp::Reverse;

use super::*;

#[test]
fn arena_search_mutations_and_snapshot_roundtrip() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"D:\", 0, Some(5));
    let proj = arena.add_child(root, "wincast", true, 0, Some(10), true);
    let src = arena.add_child(proj, "src", true, 0, Some(11), true);
    let _main = arena.add_child(src, "main.rs", false, 0, Some(12), true);
    let _cargo = arena.add_child(proj, "Cargo.toml", false, 0, Some(13), true);
    arena.cursors.push(VolumeCursor {
        volume_id: 0,
        drive_letter: b'D',
        journal_id: 99,
        next_usn: 1234,
    });

    let hits = arena.search(r"ext:rs src\main", 10, || false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, r"D:\wincast\src\main.rs");

    arena.upsert_by_path(r"D:\wincast\README.md", false, 0);
    arena.rename_by_path(r"D:\wincast\README.md", r"D:\wincast\GUIDE.md", false, 0);
    assert!(arena.search("readme", 10, || false).is_empty());
    let guide = arena.search("guide.md", 10, || false);
    assert_eq!(guide.len(), 1);
    assert_eq!(guide[0].path, r"D:\wincast\GUIDE.md");

    let fuzzy = arena.search("crgtl", 10, || false);
    assert!(fuzzy.iter().any(|h| h.name == "Cargo.toml"));

    let tmp = std::env::temp_dir().join(format!("wincast_arena_{}.bin", std::process::id()));
    arena.save_snapshot(&tmp).unwrap();
    let loaded = FileArena::load_snapshot(&tmp).unwrap();
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(loaded.alive_count(), arena.alive_count());
    assert_eq!(loaded.cursors, arena.cursors);
    let after = loaded.search("ext:toml cargo", 10, || false);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].path, r"D:\wincast\Cargo.toml");
}

#[test]
fn arena_respects_cancellation_and_frn_mutations() {
    let mut arena = FileArena::new();
    let _root = arena.add_root(r"C:\", 0, Some(5));
    arena.upsert_by_frn(0, 100, 5, "notes.txt", false);
    assert_eq!(arena.search("notes", 10, || false).len(), 1);
    assert!(arena.search("notes", 10, || true).is_empty());

    arena.upsert_by_frn(0, 100, 5, "journal.txt", false);
    assert!(arena.search("notes", 10, || false).is_empty());
    assert_eq!(
        arena.search("journal", 10, || false)[0].path,
        r"C:\journal.txt"
    );

    assert!(arena.remove_by_frn(0, 100));
    assert!(arena.search("journal", 10, || false).is_empty());
}

#[test]
fn ntfs_finalize_keeps_path_index_empty_and_uses_directory_frn_lookups() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    let dev = arena.add_ntfs_node(root, "Dev", true, 1, 0, 10);
    let _file = arena.add_ntfs_node(dev, "Hello.RS", false, 2, 0, 11);
    let _uni = arena.add_ntfs_node(dev, "Café.txt", false, 2, 0, 12);
    arena.finalize_ntfs();

    assert!(arena.path_index.is_empty());
    assert!(arena.contains_frn(0, 10));
    assert!(!arena.contains_frn(0, 11));
    assert_eq!(
        arena.search("ext:rs hello", 10, || false)[0].path,
        r"C:\Dev\Hello.RS"
    );
    assert_eq!(
        arena.search("café", 10, || false)[0].path,
        r"C:\Dev\Café.txt"
    );
    assert!(arena.remove_by_parent_frn_and_name(0, 10, "Hello.RS"));
    assert!(arena.search("hello", 10, || false).is_empty());
    assert!(!arena.remove_by_parent_frn_and_name(0, 10, "Hello.RS"));
}

#[test]
fn file_node_is_twelve_bytes_and_packs_fields() {
    assert_eq!(std::mem::size_of::<FileNode>(), 12);
    let node = FileNode::new(
        7,
        1234,
        1023,
        4095,
        FLAG_IS_DIR | FLAG_ALIVE | FLAG_NON_ASCII,
        200,
    );
    assert_eq!(node.parent, 7);
    assert_eq!(node.name_off, 1234);
    assert_eq!(node.name_len(), 1023);
    assert_eq!(node.ext_hash(), 4095);
    assert_eq!(node.depth(), 63);
    assert!(node.is_dir());
    assert!(node.is_alive());
    assert!(!node.is_ascii());
    assert_eq!(node.meta >> 31, 0);
}

#[test]
fn bulk_load_interns_repeated_names() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_ntfs_bulk_load();
    assert!(arena.names_intern.is_some());
    let dir_a = arena.add_ntfs_node(root, "DirA", true, 1, 0, 10);
    let dir_b = arena.add_ntfs_node(root, "DirB", true, 1, 0, 11);
    let f1 = arena.add_ntfs_node(dir_a, "shared_name.txt", false, 2, 0, 100);
    let f2 = arena.add_ntfs_node(dir_b, "shared_name.txt", false, 2, 0, 101);
    let f3 = arena.add_ntfs_node(dir_a, "unique.txt", false, 2, 0, 102);

    assert_eq!(
        arena.nodes[f1 as usize].name_off,
        arena.nodes[f2 as usize].name_off
    );
    assert_eq!(
        arena.nodes[f1 as usize].name_len(),
        arena.nodes[f2 as usize].name_len()
    );
    assert_ne!(
        arena.nodes[f1 as usize].name_off,
        arena.nodes[f3 as usize].name_off
    );
    let shared = b"shared_name.txt";
    let occurrences = arena
        .names
        .windows(shared.len())
        .filter(|window| *window == shared)
        .count();
    assert_eq!(occurrences, 1);

    arena.finalize_ntfs();
    assert!(arena.names_intern.is_none());
    assert_eq!(arena.search("shared_name", 10, || false).len(), 2);
}

#[test]
fn directory_only_frn_store_and_file_mutations() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_ntfs_bulk_load();
    let dir_a = arena.add_ntfs_node(root, "DirA", true, 1, 0, 10);
    let _dir_b = arena.add_ntfs_node(root, "DirB", true, 1, 0, 11);
    let _file = arena.add_ntfs_node(dir_a, "old.txt", false, 2, 0, 100);
    arena.finalize_ntfs();

    assert!(arena.contains_frn(0, 10));
    assert!(arena.contains_frn(0, 11));
    assert!(!arena.contains_frn(0, 100));

    assert!(arena.rename_file_by_parent_frn(0, 10, "old.txt", 10, "new.txt"));
    assert!(arena.search("old.txt", 10, || false).is_empty());
    assert_eq!(
        arena.search("new.txt", 10, || false)[0].path,
        r"C:\DirA\new.txt"
    );

    assert!(arena.rename_file_by_parent_frn(0, 10, "new.txt", 11, "moved.txt"));
    assert_eq!(
        arena.search("moved.txt", 10, || false)[0].path,
        r"C:\DirB\moved.txt"
    );

    assert!(arena.rename_file_by_parent_frn(0, 10, "missing.txt", 11, "upserted.txt"));
    assert_eq!(
        arena.search("upserted.txt", 10, || false)[0].path,
        r"C:\DirB\upserted.txt"
    );

    assert!(arena.remove_by_parent_frn_and_name(0, 11, "Moved.TXT"));
    assert!(arena.search("moved.txt", 10, || false).is_empty());
    assert!(!arena.remove_by_parent_frn_and_name(0, 11, "moved.txt"));

    assert!(!arena.rename_file_by_parent_frn(0, 10, "missing2.txt", 999, "x.txt"));

    let _gone = arena.add_ntfs_node(dir_a, "gone.txt", false, 2, 0, 200);
    assert!(arena.rename_file_by_parent_frn(0, 10, "gone.txt", 999, "x.txt"));
    assert!(arena.search("gone.txt", 10, || false).is_empty());
}

#[test]
fn path_filter_matches_directory_and_cross_boundary() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"D:\", 0, Some(5));
    let wincast = arena.add_child(root, "wincast", true, 0, Some(10), true);
    let src = arena.add_child(wincast, "src", true, 0, Some(11), true);
    let _main = arena.add_child(src, "main.rs", false, 0, Some(12), true);
    let _lib = arena.add_child(src, "lib.rs", false, 0, Some(13), true);
    let other = arena.add_child(wincast, "other", true, 0, Some(14), true);
    let _main_other = arena.add_child(other, "main.rs", false, 0, Some(15), true);

    let by_dir = arena.search("path:src", 10, || false);
    assert!(
        by_dir
            .iter()
            .any(|hit| hit.path == r"D:\wincast\src\main.rs")
    );
    assert!(
        by_dir
            .iter()
            .any(|hit| hit.path == r"D:\wincast\src\lib.rs")
    );
    assert!(
        !by_dir
            .iter()
            .any(|hit| hit.path == r"D:\wincast\other\main.rs")
    );

    let cross = arena.search(r"path:src\main", 10, || false);
    assert_eq!(cross.len(), 1);
    assert_eq!(cross[0].path, r"D:\wincast\src\main.rs");

    let combined = arena.search(r"ext:rs src\main", 10, || false);
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].path, r"D:\wincast\src\main.rs");

    let negated = arena.search("ext:rs !path:src", 10, || false);
    assert!(
        negated
            .iter()
            .any(|hit| hit.path == r"D:\wincast\other\main.rs")
    );
    assert!(
        !negated
            .iter()
            .any(|hit| hit.path == r"D:\wincast\src\main.rs")
    );
}

#[test]
fn load_snapshot_recomputes_twelve_bit_ext_hash() {
    let tmp = std::env::temp_dir().join(format!(
        "wincast_arena_v1_compat_{}.bin",
        std::process::id()
    ));
    let names = b"C:\\test.rs";
    let mut bytes = Vec::new();
    bytes.extend_from_slice(SNAPSHOT_MAGIC);
    bytes.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&(names.len() as u64).to_le_bytes());
    // Root directory record: old 16-bit ext_hash is intentionally arbitrary.
    bytes.extend_from_slice(&NO_PARENT.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&3u16.to_le_bytes());
    bytes.extend_from_slice(&0x1234u16.to_le_bytes());
    bytes.extend_from_slice(&[FLAG_IS_DIR | FLAG_ALIVE, 0, 0]);
    // File record with old 16-bit ext_hash that does not match the new fold.
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&3u32.to_le_bytes());
    bytes.extend_from_slice(&7u16.to_le_bytes());
    bytes.extend_from_slice(&0xABCDu16.to_le_bytes());
    bytes.extend_from_slice(&[FLAG_ALIVE, 1, 0]);
    bytes.extend_from_slice(names);
    std::fs::write(&tmp, &bytes).unwrap();

    let loaded = FileArena::load_snapshot(&tmp).unwrap();
    let _ = std::fs::remove_file(&tmp);
    let hits = loaded.search("ext:rs test", 10, || false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, r"C:\test.rs");
}

#[test]
fn snapshot_v1_golden_bytes_and_interned_names() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_ntfs_bulk_load();
    let a = arena.add_ntfs_node(root, "A", true, 1, 0, 6);
    let dead = arena.add_ntfs_node(root, "gone", false, 1, 0, 7);
    let b = arena.add_ntfs_node(root, "B", true, 1, 0, 8);
    let first = arena.add_ntfs_node(a, "x", false, 2, 0, 9);
    let second = arena.add_ntfs_node(b, "x", false, 2, 0, 10);
    assert_eq!(
        arena.nodes[first as usize].name_off,
        arena.nodes[second as usize].name_off
    );
    arena.mark_dead(dead);
    arena.cursors.push(VolumeCursor {
        volume_id: 2,
        drive_letter: b'C',
        journal_id: 0x0102,
        next_usn: -2,
    });
    let path = snapshot_temp_path(&std::env::temp_dir().join("golden.bin"));
    arena.save_snapshot(&path).unwrap();
    let expected = b"TCFX\x01\0\0\0\x01\0\0\0\x03\0\0\0C:\\\
        \x01\0\0\0\x02C\x02\x01\0\0\0\0\0\0\xfe\xff\xff\xff\xff\xff\xff\xff\
        \x05\0\0\0\x07\0\0\0\0\0\0\0\
        \xff\xff\xff\xff\0\0\0\0\x03\0\0\0\x03\0\0\
        \0\0\0\0\x03\0\0\0\x01\0\0\0\x03\x01\0\
        \0\0\0\0\x04\0\0\0\x01\0\0\0\x03\x01\0\
        \x01\0\0\0\x05\0\0\0\x01\0\0\0\x02\x02\0\
        \x02\0\0\0\x06\0\0\0\x01\0\0\0\x02\x02\0C:\\ABxx";
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    let loaded = FileArena::load_snapshot(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(loaded.reconstruct_path(3), r"C:\A\x");
    assert_eq!(loaded.reconstruct_path(4), r"C:\B\x");
}

#[test]
fn optimized_search_matches_reference() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, None);
    let dir = arena.add_child(root, "Docs", true, 0, None, false);
    let collision = (0..100_000)
        .map(|n| format!("alpha.x{n}"))
        .find(|name| hash_ext_raw(name) == hash_ext_raw("alpha.rs"))
        .unwrap();
    for name in [
        "Alpha.RS",
        "pre-alpha.txt",
        "alphabet.rs",
        "ALPHA-old.rs",
        "CAFÉ.rs",
        "café.TXT",
        &collision,
    ] {
        arena.add_child(dir, name, false, 0, None, false);
    }
    for size in [
        PARALLEL_SEARCH_THRESHOLD - 1,
        PARALLEL_SEARCH_THRESHOLD,
        PARALLEL_SEARCH_THRESHOLD + 1,
    ] {
        while arena.nodes.len() + 1 < size {
            arena.add_child(root, "noise", false, 0, None, false);
        }
        arena.add_child(root, &format!("alpha-{size}.rs"), false, 0, None, false);
        for query in [
            "alpha",
            "CAFÉ",
            "alpha !old",
            "file:al?h*.rs",
            "ext:rs alpha",
            r"path:docs alpha",
            "folder:Docs",
        ] {
            let parsed = ParsedQuery::parse(query);
            let mut reference = Vec::new();
            for (id, &node) in arena.nodes.iter().enumerate() {
                let lower = arena.node_name(node).to_lowercase();
                if node.is_alive()
                    && parsed.matches_name_fast(&lower, node.ext_hash(), node.is_dir())
                    && (!parsed.needs_path
                        || parsed.matches_path(&arena.reconstruct_path(id as u32).to_lowercase()))
                {
                    reference.push((
                        id,
                        parsed.score_candidate(&lower, node.is_dir(), node.depth()),
                    ));
                }
            }
            reference.sort_by_key(|&(id, score)| (Reverse(score), id));
            assert!(!reference.is_empty(), "{query}");
            let actual: Vec<_> = arena
                .search(query, 32, || false)
                .into_iter()
                .map(|hit| {
                    let id = reference
                        .iter()
                        .find(|&&(id, _)| arena.reconstruct_path(id as u32) == hit.path)
                        .unwrap()
                        .0;
                    (id, hit.score)
                })
                .collect();
            assert_eq!(actual, reference, "{query} at {size}");
        }
    }
}

#[test]
fn snapshot_rejects_invalid_parent_graph() {
    let path = snapshot_temp_path(&std::env::temp_dir().join("parents.bin"));
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, None);
    let a = arena.add_child(root, "a", true, 0, None, false);
    let b = arena.add_child(a, "b", true, 0, None, false);
    arena.nodes[a as usize].parent = b;
    arena.save_snapshot(&path).unwrap();
    assert!(FileArena::load_snapshot(&path).is_err());
    arena.nodes[b as usize].parent = root;
    arena.save_snapshot(&path).unwrap();
    assert_eq!(
        FileArena::load_snapshot(&path).unwrap().reconstruct_path(a),
        r"C:\b\a"
    );
    arena.nodes[b as usize].name_off = u32::MAX;
    arena.save_snapshot(&path).unwrap();
    assert!(FileArena::load_snapshot(&path).is_err());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn snapshot_loads_shared_name_offsets_without_compaction() {
    let path = snapshot_temp_path(&std::env::temp_dir().join("intern.bin"));
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_ntfs_bulk_load();
    for (i, dir) in ["a", "b"].into_iter().enumerate() {
        let parent = arena.add_ntfs_node(root, dir, true, 1, 0, 6 + i as u64);
        arena.add_ntfs_node(parent, "same.txt", false, 2, 0, 10 + i as u64);
    }
    arena.finalize_ntfs();
    arena.save_snapshot(&path).unwrap();
    let loaded = FileArena::load_snapshot(&path).unwrap();
    assert_eq!(loaded.nodes[2].name_off, loaded.nodes[4].name_off);
    assert_eq!(loaded.reconstruct_path(4), r"C:\b\same.txt");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cancellation_can_reenter_fuzzy_search() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, None);
    arena.add_child(root, "alpha", false, 0, None, false);
    let hits = arena.search("aph", 1, || {
        assert_eq!(arena.search("aph", 1, || false).len(), 1);
        false
    });
    assert_eq!(hits[0].name, "alpha");
}

#[test]
fn ntfs_volume_rollback_discards_partial_nodes() {
    let mut arena = FileArena::with_capacity(16);
    arena.begin_ntfs_bulk_load();
    let c_root = arena.add_root(r"C:\", 0, Some(5));
    arena.add_ntfs_node(c_root, "keep.txt", false, 1, 0, 10);

    let checkpoint = arena.ntfs_checkpoint();
    let d_root = arena.add_root(r"D:\", 1, Some(5));
    let d_dir = arena.add_ntfs_node(d_root, "partial_dir", true, 1, 1, 20);
    arena.add_ntfs_node(d_dir, "partial.txt", false, 2, 1, 21);

    arena.rollback_ntfs_volume(1, checkpoint);
    arena.finalize_ntfs();

    assert_eq!(arena.alive_count(), 2);
    assert!(arena.contains_frn(0, 5));
    assert!(!arena.contains_frn(1, 5));
    assert!(!arena.contains_frn(1, 20));
    assert!(arena.search("partial", 10, || false).is_empty());
    assert_eq!(arena.search("keep", 10, || false).len(), 1);
}
