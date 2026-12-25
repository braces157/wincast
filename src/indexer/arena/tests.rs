use super::snapshot::snapshot_temp_path;
use super::*;
use crate::indexer::query::ParsedQuery;
use std::cmp::Reverse;
use std::collections::BTreeMap;

fn temp_file(name: &str) -> std::path::PathBuf {
    snapshot_temp_path(&std::env::temp_dir().join(name))
}

fn paths(arena: &FileArena, query: &str) -> Vec<String> {
    let hits = arena.search(query, 10, || false);
    hits.into_iter().map(|hit| hit.path).collect()
}

impl FileArena {
    /// Every entry must know how many folders it is in.
    pub(in crate::indexer) fn check_depths(&self) {
        for (idx, node) in (0..).zip(&*self.nodes) {
            if node.is_alive() {
                let depth = (self.chain(idx).count() - 1).min(31);
                let path = self.reconstruct_path(idx);
                assert_eq!(usize::from(node.depth()), depth, "{path}");
            }
        }
    }
}

fn all_entries(arena: &FileArena) -> BTreeMap<String, bool> {
    arena.check_depths();
    let alive = |(_, node): &(u32, &FileNode)| node.is_alive();
    let entries: Vec<_> = (0..).zip(&*arena.nodes).filter(alive).collect();
    let map: BTreeMap<_, _> = entries
        .iter()
        .map(|(idx, node)| (arena.reconstruct_path(*idx), node.is_dir()))
        .collect();
    assert_eq!(map.len(), entries.len(), "an entry is stored twice");
    assert_eq!(map.len(), arena.alive_count());
    map
}

/// What `search` must return, found by looking at every entry one by one.
fn slow_search(arena: &FileArena, query: &str, limit: usize) -> Vec<(String, i64)> {
    let parsed = ParsedQuery::parse(query);
    let mut found = Vec::new();
    for (idx, &node) in (0..).zip(&*arena.nodes) {
        let lower = arena.names.real(node.name()).to_lowercase();
        if node.is_alive()
            && parsed.accepts_kind(node.is_dir())
            && parsed.matches_lower(&lower)
            && (!parsed.needs_path
                || parsed.matches_path(&arena.reconstruct_path(idx).to_lowercase()))
        {
            let place = parsed.place_score(node.is_dir(), node.depth());
            found.push((idx, parsed.name_score_lower(&lower) + place));
        }
    }
    found.sort_by_key(|&(idx, score)| (Reverse(score), idx));
    found.truncate(limit);
    let named = |(idx, score)| (arena.reconstruct_path(idx), score);
    found.into_iter().map(named).collect()
}

/// Returns how many entries fit. When none do, `search` may offer names that nearly fit.
fn assert_same_as_slow_search(arena: &FileArena, query: &str, limit: usize) -> usize {
    let hits = arena.search(query, limit, || false);
    let hits: Vec<_> = hits.into_iter().map(|hit| (hit.path, hit.score)).collect();
    let expected = slow_search(arena, query, limit);
    if !expected.is_empty() || ParsedQuery::parse(query).needs_path {
        assert_eq!(hits, expected, "{query}");
    }
    expected.len()
}

/// Applies a change to a file the way the journal reports it, by the number of its folder.
fn set_file(arena: &mut FileArena, folder: u64, name: &str, exists: bool) {
    let folder = arena.get_frn(0, folder).unwrap();
    match exists {
        true => arena.put_file(folder, name),
        false => arena.remove_file(folder, name),
    }
}

fn set_folder(arena: &mut FileArena, number: u64, folder: u64, name: &str) -> bool {
    let folder = arena.get_frn(0, folder).unwrap();
    arena.put_folder(0, number, folder, name)
}

/// The same index, used from a file. The index comes second, because the last variable is dropped
/// first and the file can only be deleted after that.
fn moved_to_file(arena: &FileArena) -> (TempFile, FileArena) {
    let file = TempFile(temp_file("in-place.bin"));
    arena.save_snapshot(&file.0).unwrap();
    let arena = FileArena::use_snapshot(&file.0).unwrap();
    assert!(arena.is_in_file());
    (file, arena)
}

struct TempFile(std::path::PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let is_gone = std::fs::remove_file(&self.0).is_ok() || !self.0.exists();
        assert!(
            is_gone || std::thread::panicking(),
            "the file is still in use"
        );
    }
}

#[test]
fn arena_search_mutations_and_snapshot_roundtrip() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"D:\", 0, Some(5));
    let proj = arena.add_child(root, "wincast", true, 0, Some(10));
    let src = arena.add_child(proj, "src", true, 0, Some(11));
    arena.add_child(src, "main.rs", false, 0, Some(12));
    arena.add_child(proj, "Cargo.toml", false, 0, Some(13));
    arena.cursors.push(VolumeCursor {
        volume_id: 0,
        drive_letter: b'D',
        journal_id: 99,
        next_usn: 1234,
    });
    assert_eq!(
        paths(&arena, r"ext:rs src\main"),
        [r"D:\wincast\src\main.rs"]
    );

    assert!(arena.upsert_by_path(r"D:\wincast\README.md", false, 0));
    assert!(arena.rename_by_path(r"D:\wincast\README.md", r"D:\wincast\GUIDE.md", false, 0));
    assert!(paths(&arena, "readme").is_empty());
    assert_eq!(paths(&arena, "guide.md"), [r"D:\wincast\GUIDE.md"]);
    assert_eq!(paths(&arena, "crgtl"), [r"D:\wincast\Cargo.toml"]);

    let file = temp_file("roundtrip.bin");
    arena.save_snapshot(&file).unwrap();
    let loaded = FileArena::load_snapshot(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(all_entries(&loaded), all_entries(&arena));
    assert_eq!(loaded.cursors, arena.cursors);
    assert_eq!(loaded.roots, arena.roots);
    assert_eq!(paths(&loaded, "ext:toml cargo"), [r"D:\wincast\Cargo.toml"]);
}

#[test]
fn a_cancelled_search_returns_nothing() {
    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    set_file(&mut arena, 5, "notes.txt", true);
    assert_eq!(paths(&arena, "notes").len(), 1);
    assert!(arena.search("notes", 10, || true).is_empty());
}

#[test]
fn a_loaded_disk_finds_folders_by_number_and_files_by_name() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_loading();
    let dev = arena.add_ntfs_node(root, "Dev", true, 0, 10);
    arena.add_ntfs_node(dev, "Hello.RS", false, 0, 11);
    arena.add_ntfs_node(dev, "Café.txt", false, 0, 12);
    arena.finish_loading();

    assert!(arena.contains_frn(0, 5) && arena.contains_frn(0, 10));
    assert!(!arena.contains_frn(0, 11));
    assert_eq!(paths(&arena, "ext:rs hello"), [r"C:\Dev\Hello.RS"]);
    assert_eq!(paths(&arena, "café"), [r"C:\Dev\Café.txt"]);
    assert_eq!(paths(&arena, "CAFÉ"), [r"C:\Dev\Café.txt"]);
    set_file(&mut arena, 10, "HELLO.rs", false);
    assert!(paths(&arena, "hello").is_empty());
    // A change that was read twice, once by the scan and once from the journal.
    set_file(&mut arena, 10, "Café.txt", true);
    assert_eq!(paths(&arena, "café").len(), 1);
    assert_eq!(arena.alive_count(), 3);
}

#[test]
fn file_node_is_eight_bytes_and_packs_fields() {
    let mut node = FileNode::new(7, (1 << 25) - 1, true, 200);
    assert_eq!(
        (node.parent, node.name(), node.depth()),
        (7, (1 << 25) - 1, 31)
    );
    assert!(node.is_dir() && node.is_alive());
    node.set_name(1234);
    node.set_depth(3);
    node.set_dir(false);
    node.kill();
    assert_eq!((node.parent, node.name(), node.depth()), (7, 1234, 3));
    assert!(!node.is_dir() && !node.is_alive());
}

#[test]
fn each_name_is_stored_once_and_in_order() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_loading();
    for (number, dir) in (10..).zip(["b", "A", "éa", "a"]) {
        let dir = arena.add_ntfs_node(root, dir, true, 0, number);
        for name in ["same.txt", "Same.txt", "zz", "Éa", "same.txt.bak"] {
            arena.add_ntfs_node(dir, name, false, 0, 0);
        }
    }
    arena.finish_loading();
    let names = |arena: &FileArena| -> Vec<String> {
        let ids = 0..arena.names.len() as u32;
        ids.map(|id| arena.names.real(id)).collect()
    };
    let sorted = [
        "A",
        "a",
        "b",
        r"C:\",
        "Same.txt",
        "same.txt",
        "same.txt.bak",
        "zz",
        "Éa",
        "éa",
    ];
    assert_eq!(names(&arena), sorted);
    assert_eq!(arena.search("same.txt", 50, || false).len(), 12);

    // Later entries reuse the names. A name that nobody has any more is dropped.
    for path in [r"C:\b\New\zz", r"C:\b\New\new", r"C:\éa\new", r"C:\b\gone"] {
        assert!(arena.upsert_by_path(path, false, 0));
    }
    assert!(arena.remove_by_path(r"C:\b\gone"));
    arena.compact();
    let mut sorted: Vec<&str> = sorted.into();
    sorted.splice(4..4, ["New", "new"]);
    assert_eq!(names(&arena), sorted);
}

#[test]
fn names_come_back_exactly_as_they_were() {
    let long = "Long Name ".repeat(12);
    let real = [
        "README.md",
        "readme.TXT",
        "ÄÖÜ.TXT",
        "äöü.rs",
        "straẞe",
        "ȺAẞ",
        "İstanbul",
        "K",
        "日本語.TXT",
        "Mixed Ünïcode CASE.Rs",
        long.as_str(),
        "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    ];
    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    for name in real {
        // The last letters of a name must not run into the next one.
        set_file(&mut arena, 5, name, true);
        set_file(&mut arena, 5, &format!("{name}Z"), true);
    }
    let count = arena.alive_count();
    for step in 0..3 {
        let (_guard, file) = moved_to_file(&arena);
        for arena in [&arena, &file] {
            for name in real {
                let hits = paths(arena, &format!("\"{name}\""));
                let expected = format!(r"C:\{name}");
                assert!(hits.contains(&expected), "{name} {step} {hits:?}");
                assert!(hits.contains(&format!("{expected}Z")), "{name} {step}");
            }
            assert_eq!(all_entries(arena).len(), count);
        }
        arena.compact();
    }
}

#[test]
fn entries_of_different_folders_never_share_a_hash() {
    use super::names::place_hash;
    let mut seen = std::collections::HashSet::new();
    for folder in 0..2_000 {
        for name in ["a", "b", "c", "aa", "ab", "ba", "z", "é", "x1", "x2", "a b"] {
            assert!(seen.insert(place_hash(folder, name)), "{folder} {name}");
        }
    }
}

#[test]
fn files_and_folders_follow_the_journal() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_loading();
    let dir_a = arena.add_ntfs_node(root, "DirA", true, 0, 10);
    arena.add_ntfs_node(root, "DirB", true, 0, 11);
    arena.add_ntfs_node(dir_a, "old.txt", false, 0, 100);
    arena.finish_loading();
    let (_guard, file) = moved_to_file(&arena);
    for mut arena in [arena, file] {
        // Reported again, and under a name that differs only in case.
        for name in ["old.txt", "Old.TXT"] {
            set_file(&mut arena, 10, name, true);
            assert_eq!(paths(&arena, "old"), [format!(r"C:\DirA\{name}")]);
        }
        assert!(!set_folder(&mut arena, 10, 11, "Moved"));
        assert_eq!(paths(&arena, "old"), [r"C:\DirB\Moved\Old.TXT"]);
        // Only a folder that comes from elsewhere may have contents that nobody reported.
        assert!(set_folder(&mut arena, 12, 5, "New"));
        assert!(!set_folder(&mut arena, 12, 5, "New"));
        // A file cannot take away a folder, and the other way round.
        set_file(&mut arena, 5, "new", false);
        assert_eq!(paths(&arena, "new"), [r"C:\New"]);
        // Another folder has the name now, so the old one is gone with everything in it.
        assert!(set_folder(&mut arena, 13, 5, "dirb"));
        assert!(paths(&arena, "old").is_empty());
        assert!(!arena.contains_frn(0, 10) && !arena.contains_frn(0, 11));
        arena.remove_folder(0, 13);
        arena.remove_folder(0, 13);
        assert_eq!(all_entries(&arena).len(), 2);
        assert!(arena.contains_frn(0, 5) && arena.contains_frn(0, 12));
    }
}

#[test]
fn saving_over_an_existing_file_leaves_one_entry() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    for name in ["report.docx", "~temp1.tmp"] {
        arena.add_child(root, name, false, 0, None);
    }
    arena.compact();
    assert!(arena.rename_by_path(r"C:\~temp1.tmp", r"C:\report.docx", false, 0));
    assert_eq!(paths(&arena, "report"), [r"C:\report.docx"]);
    set_file(&mut arena, 5, "~temp2.tmp", true);
    set_file(&mut arena, 5, "~temp2.tmp", false);
    set_file(&mut arena, 5, "Report.docx", true);
    assert_eq!(paths(&arena, "report"), [r"C:\Report.docx"]);
    assert!(paths(&arena, "temp").is_empty());
    assert_eq!(arena.alive_count(), 2);
}

#[test]
fn a_file_that_replaces_a_folder_has_nothing_in_it() {
    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    for (compact, name) in [(false, "one"), (true, "two"), (true, "three")] {
        assert!(arena.upsert_by_path(&format!(r"C:\{name}\in\deep.txt"), false, 0));
        if compact {
            arena.compact();
        }
        match name {
            "three" => set_file(&mut arena, 5, "THREE", true),
            _ => assert!(arena.upsert_by_path(&format!(r"C:\{name}"), false, 0)),
        }
    }
    let files = [
        (r"C:\", true),
        (r"C:\THREE", false),
        (r"C:\one", false),
        (r"C:\two", false),
    ];
    assert_eq!(
        all_entries(&arena),
        files.map(|(path, dir)| (path.into(), dir)).into()
    );
}

#[test]
fn moving_a_folder_moves_everything_in_it() {
    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    for path in [r"C:\a\b\c\deep.txt", r"C:\a\b\near.txt", r"C:\other\x.txt"] {
        assert!(arena.upsert_by_path(path, false, 0));
    }
    arena.compact();
    assert!(arena.rename_by_path(r"C:\a\b", r"C:\other\place\b2", true, 0));
    assert_eq!(paths(&arena, "deep"), [r"C:\other\place\b2\c\deep.txt"]);
    assert_eq!(paths(&arena, "near"), [r"C:\other\place\b2\near.txt"]);
    assert_same_as_slow_search(&arena, "txt", 20);
    let deep = arena.find_path(r"C:\other\place\b2\c\deep.txt").unwrap();
    assert_eq!(arena.node_depth(deep), 5);
    // A folder cannot be moved into itself. Its entry is replaced by the reported one.
    assert!(arena.rename_by_path(r"C:\other", r"C:\other\place\inside", true, 0));
    assert!(
        all_entries(&arena)
            .keys()
            .all(|path| path.starts_with(r"C:\"))
    );
    // Folders that leave the index take their contents along.
    assert!(arena.remove_by_path(r"C:\other"));
    assert!(paths(&arena, "txt").is_empty());
}

#[test]
fn path_filter_matches_directory_and_cross_boundary() {
    let mut arena = FileArena::new();
    arena.add_root(r"D:\", 0, Some(5));
    for path in [
        r"D:\wincast\src\main.rs",
        r"D:\wincast\src\lib.rs",
        r"D:\wincast\other\main.rs",
        r"D:\wincast\CAFÉ src\main.rs",
    ] {
        arena.upsert_by_path(path, false, 0);
    }
    arena.add_root(r"D:\Work\Src Stuff", 1, None);
    arena.upsert_by_path(r"D:\Work\Src Stuff\main.rs", false, 1);
    for compact in [false, true] {
        if compact {
            arena.compact();
        }
        let main = r"D:\wincast\src\main.rs";
        assert_eq!(paths(&arena, r"wincast\src\main"), [main]);
        assert_eq!(paths(&arena, r"ext:rs D:\wincast\src\m"), [main]);
        assert_eq!(assert_same_as_slow_search(&arena, r"src\", 50), 3);
        for (query, count) in [
            ("path:src", 7),
            (r"path:src\main", 2),
            (r"ext:rs !path:src", 1),
            (r"path:café", 2),
            (r"path:café\main", 0),
            (r"path:café*main", 0),
            (r"path:*café*main*", 1),
            (r"path:work\src", 2),
            (r"path:d:\w", 10),
            (r"path:stuff\main.rs", 1),
            (r"folder: path:wincast\", 3),
        ] {
            assert_eq!(
                assert_same_as_slow_search(&arena, query, 50),
                count,
                "{query}"
            );
        }
    }
}

#[test]
fn a_damaged_file_is_not_used() {
    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    for path in [r"C:\a\Été.txt", r"C:\a\b\c.txt", r"C:\d"] {
        assert!(arena.upsert_by_path(path, false, 0));
    }
    let file = TempFile(temp_file("damaged.bin"));
    arena.save_snapshot(&file.0).unwrap();
    let good = std::fs::read(&file.0).unwrap();
    let loads = |bytes: &[u8]| {
        std::fs::write(&file.0, bytes).unwrap();
        let in_place = FileArena::use_snapshot(&file.0).is_ok();
        assert_eq!(in_place, FileArena::load_snapshot(&file.0).is_ok());
        in_place
    };
    assert!(loads(&good));
    // The header, and the start of each list.
    let lists = (4_096..good.len()).step_by(4_096);
    for at in (0..24 + 8 * 32).chain(lists.filter(|&at| good[at..at + 8] != [0; 8])) {
        let mut bad = good.clone();
        bad[at] ^= 1;
        assert!(!loads(&bad), "byte {at}");
    }
    for len in [0, 3, 100, 4_096, 8_192, good.len() / 2] {
        assert!(!loads(&good[..len]), "{len} bytes");
    }
    assert!(FileArena::load_snapshot(&temp_file("missing.bin")).is_err());
}

#[test]
fn changes_to_an_index_in_a_file_stay_in_memory() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, Some(5));
    arena.begin_loading();
    let dir = arena.add_ntfs_node(root, "Dir", true, 0, 10);
    for number in 0..30_000 {
        arena.add_ntfs_node(dir, &format!("File {number}"), false, 0, 0);
    }
    arena.finish_loading();
    arena.scanned_at = 77;
    let (file, mut arena) = moved_to_file(&arena);
    let before = std::fs::read(&file.0).unwrap();
    assert_eq!(arena.nodes.changed_bytes(), 0);

    set_file(&mut arena, 10, "File 7", false);
    set_file(&mut arena, 10, "Übrig.TXT", true);
    assert!(arena.nodes.changed_bytes() <= 2 * 4_096);
    assert!(
        paths(&arena, "\"file 7\"")
            .iter()
            .all(|path| path != r"C:\Dir\File 7")
    );
    assert_eq!(paths(&arena, "übrig"), [r"C:\Dir\Übrig.TXT"]);
    // An index can be saved with unsorted entries, but not over the file it is using.
    assert!(arena.needs_compaction() && !arena.is_untidy());
    assert!(arena.save_snapshot(&file.0).is_err());
    let (_guard, again) = moved_to_file(&arena);
    assert_eq!(all_entries(&again), all_entries(&arena));
    assert_eq!(paths(&again, "übrig"), [r"C:\Dir\Übrig.TXT"]);
    assert_eq!((again.scanned_at, &again.roots), (77, &arena.roots));
    assert!(again.contains_frn(0, 10));

    // More than there is room for in the file.
    arena.batch(|arena| {
        let dir = arena.get_frn(0, 10).unwrap();
        for number in 0..70_000 {
            arena.put_file(dir, &format!("a rather long name for file number {number}"));
        }
    });
    assert!(!arena.is_in_file() && !arena.needs_compaction());
    assert_eq!(arena.alive_count(), 100_002);
    assert_eq!(paths(&arena, "\"number 69999\"").len(), 1);
    assert_eq!(std::fs::read(&file.0).unwrap(), before);
    arena.save_snapshot(&file.0).unwrap();
}

#[test]
fn optimized_search_matches_reference() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, None);
    arena.begin_loading();
    let dir = arena.add_child(root, "Docs", true, 0, None);
    let queries = [
        "alpha",
        "alp",
        "a",
        "CAFÉ",
        "caf",
        "é",
        "alpha !old",
        "file:al?h*.rs",
        "ext:rs alpha",
        r"path:docs alpha",
        r"docs\alpha",
        "folder:Docs",
        "ha old",
        "ext:rs",
        "!a",
    ];
    for name in [
        "Alpha.RS",
        "pre-alpha.txt",
        "alphabet.rs",
        "ALPHA-old.rs",
        "CAFÉ.rs",
        "café.TXT",
        "alphé.rs",
        "alpha.rust",
        "alpha",
    ] {
        arena.add_child(dir, name, false, 0, None);
        arena.add_child(root, name, false, 0, None);
    }
    // Enough names to be read by several threads.
    for number in 0..70_000 {
        arena.add_child(root, &format!("noise {number}"), false, 0, None);
        if number % 7_000 == 0 {
            arena.add_child(dir, &format!("alpha-{number}.rs"), false, 0, None);
        }
    }
    arena.finish_loading();
    let mut counts = Vec::new();
    for _ in 0..2 {
        for limit in [3, 40] {
            for query in queries {
                let found = assert_same_as_slow_search(&arena, query, limit);
                assert!(found > 0, "{query}");
                counts.push(found);
            }
        }
        // The same with entries that are not sorted in yet.
        for name in ["Alpine.rs", "alpha new.rs", "É.rs"] {
            assert!(arena.upsert_by_path(&format!(r"C:\{name}"), false, 0));
        }
        assert!(arena.rename_by_path(r"C:\Alpha.RS", r"C:\Docs\Alpaca.rs", false, 0));
        assert!(arena.rename_by_path(r"C:\Docs", r"C:\Docs2", true, 0));
        assert!(arena.rename_by_path(r"C:\Docs2", r"C:\Docs", true, 0));
    }
}

/// Applies the same random changes to the index and to a plain list of paths.
#[test]
fn random_changes_give_the_same_files_as_a_plain_list() {
    const NAMES: [&str; 12] = [
        "a",
        "A.txt",
        "b",
        "b.txt",
        "Été",
        "été.txt",
        "data",
        "Data.txt",
        "x y",
        "build.rs",
        "index.js",
        "a.b.c",
    ];
    for seed in 1..=6u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut random = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let mut _guard = TempFile(temp_file("none.bin"));
        let mut arena = FileArena::new();
        arena.add_root(r"C:\", 0, None);
        arena.add_root(r"D:\Work\Área", 1, None);
        let mut model: BTreeMap<String, bool> =
            [(r"C:\".into(), true), (r"D:\Work\Área".into(), true)].into();
        let find = |model: &BTreeMap<String, bool>, path: &str| {
            let lower = path.to_lowercase();
            model
                .keys()
                .find(|known| known.to_lowercase() == lower)
                .cloned()
        };
        for step in 0..1_500 {
            let any = |random: &mut dyn FnMut(usize) -> usize, dirs_only: bool| {
                let known: Vec<&String> = model
                    .iter()
                    .filter(|(_, dir)| **dir || !dirs_only)
                    .map(|(p, _)| p)
                    .collect();
                known[random(known.len())].clone()
            };
            let join = |dir: &str, name: &str| format!("{}\\{name}", dir.trim_end_matches('\\'));
            let is_root = |path: &str| path == r"C:\" || path == r"D:\Work\Área";
            let inside = |path: &str, dir: &str| path == dir || path.starts_with(&join(dir, ""));
            let from = any(&mut random, false);
            let to = join(&any(&mut random, true), NAMES[random(NAMES.len())]);
            match random(10) {
                0..=5 => {
                    let is_dir = random(3) == 0;
                    if find(&model, &to).is_none() {
                        assert!(arena.upsert_by_path(&to, is_dir, 0));
                        model.insert(to, is_dir);
                    }
                }
                6 | 7 => {
                    let is_dir = model[&from];
                    let replaced = find(&model, &to).filter(|old| *old != from);
                    let can_replace = replaced.as_ref().is_none_or(|old| !is_dir && !model[old]);
                    if !is_root(&from) && !inside(&to, &from) && can_replace {
                        assert!(arena.rename_by_path(&from, &to, is_dir, 0));
                        replaced.map(|old| model.remove(&old));
                        let moved: Vec<String> =
                            model.keys().filter(|p| inside(p, &from)).cloned().collect();
                        for old in moved {
                            let kind = model.remove(&old).unwrap();
                            model.insert(format!("{to}{}", &old[from.len()..]), kind);
                        }
                    }
                }
                8 if !is_root(&from) => {
                    assert!(arena.remove_by_path(&from.to_uppercase()));
                    assert!(!arena.remove_by_path(&from));
                    model.retain(|path, _| !inside(path, &from));
                }
                _ if step % 5 == 0 => arena.compact(),
                _ if step % 5 == 1 => {
                    let (file, moved) = moved_to_file(&arena);
                    (arena, _guard) = (moved, file);
                }
                _ => {}
            }
            if step % 50 == 0 {
                assert_eq!(all_entries(&arena), model, "seed {seed} step {step}");
                let queries = [
                    "a",
                    "txt",
                    "été",
                    "b !x",
                    r"path:data txt",
                    r"a\b",
                    "folder:",
                    "e t",
                ];
                for query in queries {
                    assert_same_as_slow_search(&arena, query, 15);
                }
            }
        }
        let file = TempFile(temp_file("random.bin"));
        arena.save_snapshot(&file.0).unwrap();
        let loaded = FileArena::load_snapshot(&file.0).unwrap();
        assert_eq!(all_entries(&loaded), model, "seed {seed} after saving");
    }
}

#[test]
fn many_new_files_are_sorted_in_without_being_asked() {
    let mut arena = FileArena::new();
    arena.add_root(r"C:\", 0, Some(5));
    let change = |arena: &mut FileArena, count: usize, exists: bool| {
        arena.batch(|arena| {
            for number in 0..count {
                set_file(arena, 5, &format!("file {number}"), exists);
            }
        });
    };
    change(&mut arena, 9_000, true);
    assert!(!arena.needs_compaction());
    assert_eq!(arena.alive_count(), 9_001);
    change(&mut arena, 8_900, false);
    assert_eq!(arena.search("file", 500, || false).len(), 100);
    assert_eq!(paths(&arena, "file 8950"), [r"C:\file 8950"]);
}

#[test]
fn cancellation_can_reenter_fuzzy_search() {
    let mut arena = FileArena::new();
    let root = arena.add_root(r"C:\", 0, None);
    arena.add_child(root, "alpha", false, 0, None);
    arena.compact();
    let hits = arena.search("aph", 1, || {
        assert_eq!(arena.search("aph", 1, || false).len(), 1);
        false
    });
    assert_eq!(hits[0].name, "alpha");
}
