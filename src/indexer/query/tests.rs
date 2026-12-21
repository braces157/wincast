use super::*;

#[test]
fn parses_everything_filters_and_matches_correctly() {
    let q = ParsedQuery::parse(r#"ext:rs;toml !target src\main cargo"#);
    assert_eq!(q.kind, KindFilter::Any);
    assert_eq!(q.extensions.len(), 2);
    assert!(q.needs_path);
    assert!(q.matches_name_fast("cargo.toml", hash_ext("toml"), false));
    assert!(!q.matches_name_fast("cargo.lock", hash_ext("lock"), false));
    assert!(!q.matches_name_fast("cargo.toml", hash_ext("toml"), true));
    assert!(q.matches_path(r"d:\wincast\src\main\cargo.toml"));
    assert!(!q.matches_path(r"d:\wincast\target\cargo.toml"));
}

#[test]
fn supports_folder_file_wildcards_and_quotes() {
    let fq = ParsedQuery::parse(r#"folder: "my docs" !backup"#);
    assert_eq!(fq.kind, KindFilter::FoldersOnly);
    assert!(fq.matches_name_fast("my docs 2026", 0, true));
    assert!(!fq.matches_name_fast("my docs backup", 0, true));
    assert!(!fq.matches_name_fast("my docs 2026", 0, false));

    let wq = ParsedQuery::parse("file: report_20??*.pdf");
    assert_eq!(wq.kind, KindFilter::FilesOnly);
    assert!(wq.matches_name_fast("report_2026_final.pdf", hash_ext("pdf"), false));
    assert!(!wq.matches_name_fast("report_1999.pdf", hash_ext("pdf"), false));
}

#[test]
fn scores_exact_and_prefix_above_deep_substring() {
    let q = ParsedQuery::parse("cargo");
    let exact = q.score_candidate("cargo.toml", false, 2);
    let prefix = q.score_candidate("cargo_helper.rs", false, 2);
    let deep = q.score_candidate("my_cargo_cache.rs", false, 8);
    assert!(exact > prefix && prefix > deep);
}

#[test]
fn hash_ext_is_twelve_bit_and_matches_raw() {
    for ext in ["rs", "toml", "c", "longextension12", "x", "pdf"] {
        let h = hash_ext(ext);
        assert!((1..=4095).contains(&h), "ext {ext} hashed to {h}");
        assert_eq!(hash_ext_raw(&format!("FILE.{ext}")), h);
        assert_eq!(
            hash_ext_raw(&format!("FILE.{}", ext.to_ascii_uppercase())),
            h
        );
    }
    assert_eq!(hash_ext(""), 0);
    assert_eq!(hash_ext_raw("no_extension"), 0);
}

#[test]
fn ascii_ci_scoring_matches_lowercased_scoring() {
    let queries = [
        "cargo",
        "cargo toml",
        "ext:rs cargo",
        "report_2026",
        "crgtl",
        "!backup",
        "file: *.pdf",
    ];
    let names = [
        "Cargo.toml",
        "cargo_helper.rs",
        "my_cargo_cache.rs",
        "report_2026_final.pdf",
        "MY-BACKUP.ZIP",
        "foo_bar.TXT",
        ".gitignore",
        "trailing.",
        "CARGO",
    ];
    for query in queries {
        let parsed = ParsedQuery::parse(query);
        for name in names {
            let lower = name.to_ascii_lowercase();
            for is_dir in [false, true] {
                for depth in [0u8, 2, 8, 63] {
                    assert_eq!(
                        parsed.score_candidate_ascii_ci(name, is_dir, depth),
                        parsed.score_candidate(&lower, is_dir, depth),
                        "query={query:?} name={name:?} dir={is_dir} depth={depth}"
                    );
                }
            }
        }
    }
}

#[test]
fn ascii_ci_search_handles_long_and_edge_inputs() {
    let long = "xxabcxxxxxxABCxxxxxxzzz";
    assert_eq!(find_ascii_ci(long.as_bytes(), b"abc"), Some(2));
    assert_eq!(find_ascii_ci(long.as_bytes(), b"abcx"), Some(2));
    assert_eq!(find_ascii_ci(long.as_bytes(), b"zzz"), Some(20));
    assert_eq!(find_ascii_ci(long.as_bytes(), b"xzz"), Some(19));
    assert_eq!(find_ascii_ci(long.as_bytes(), b"nope"), None);
    assert!(contains_ascii_ci(b"", b""));
    assert!(contains_ascii_ci(b"anything", b""));
    assert!(!contains_ascii_ci(b"", b"a"));
    assert_eq!(find_ascii_ci(b"aaaaab", b"aab"), Some(3));
    assert!(is_word_boundary_match_ascii_ci(b"my-cargo.rs", b"cargo"));
    assert!(!is_word_boundary_match_ascii_ci(b"mycargo.rs", b"cargo"));
    assert!(is_word_boundary_match_ascii_ci(b"cargo.rs", b"cargo"));
}
