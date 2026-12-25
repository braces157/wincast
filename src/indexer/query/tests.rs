use super::*;

#[test]
fn parses_everything_filters_and_matches_correctly() {
    let q = ParsedQuery::parse(r#"ext:rs;toml !target src\main cargo"#);
    assert_eq!(q.kind, KindFilter::Any);
    assert_eq!(q.extensions.len(), 2);
    assert!(q.needs_path);
    assert!(q.matches_lower("cargo.toml"));
    assert!(!q.matches_lower("cargo.lock"));
    assert!(q.accepts_kind(false) && !q.accepts_kind(true));
    assert!(q.matches_path(r"d:\wincast\src\main\cargo.toml"));
    assert!(!q.matches_path(r"d:\wincast\target\cargo.toml"));
}

#[test]
fn supports_folder_file_wildcards_and_quotes() {
    let fq = ParsedQuery::parse(r#"folder: "my docs" !backup"#);
    assert_eq!(fq.kind, KindFilter::FoldersOnly);
    assert!(fq.matches_lower("my docs 2026"));
    assert!(!fq.matches_lower("my docs backup"));
    assert!(fq.accepts_kind(true) && !fq.accepts_kind(false));

    let wq = ParsedQuery::parse("file: report_20??*.pdf");
    assert_eq!(wq.kind, KindFilter::FilesOnly);
    assert!(wq.accepts_kind(false) && !wq.accepts_kind(true));
    assert!(wq.matches_lower("report_2026_final.pdf"));
    assert!(!wq.matches_lower("report_1999.pdf"));
}

#[test]
fn scores_exact_and_prefix_above_deep_substring() {
    let q = ParsedQuery::parse("cargo");
    let score = |name, depth| q.name_score_lower(name) + q.place_score(false, depth);
    let exact = score("cargo.toml", 2);
    let prefix = score("cargo_helper.rs", 2);
    let deep = score("my_cargo_cache.rs", 8);
    assert!(exact > prefix && prefix > deep);
}

#[test]
fn the_deepest_name_that_starts_with_the_word_beats_any_other() {
    for query in [
        "cargo",
        "cargo !old",
        "ext:rs cargo",
        r"path:src cargo",
        "file: cargo",
    ] {
        assert_eq!(
            ParsedQuery::parse(query).leading_word(),
            Some("cargo"),
            "{query}"
        );
    }
    for query in [
        "cargo toml",
        "car*go",
        "ext:rs",
        "!cargo",
        r"path:src",
        "cargo *.rs",
    ] {
        assert_eq!(ParsedQuery::parse(query).leading_word(), None, "{query}");
    }
    let q = ParsedQuery::parse("cargo");
    let worst = q.name_score_lower(&format!("cargo{}", "x".repeat(200))) + q.place_score(false, 31);
    assert!(worst > ParsedQuery::MAX_SCORE_ELSEWHERE);
    let best_elsewhere = q.name_score_lower("a-cargo") + q.place_score(true, 0);
    assert!(best_elsewhere <= ParsedQuery::MAX_SCORE_ELSEWHERE);
}

#[test]
fn an_extension_needs_a_name_in_front_of_it() {
    let q = ParsedQuery::parse("ext:.RS;toml");
    for name in ["main.rs", "a.b.toml"] {
        assert!(q.matches_lower(name), "{name}");
    }
    for name in [".rs", "rs", "main.rs.bak", "main.", "main"] {
        assert!(!q.matches_lower(name), "{name}");
    }
}

#[test]
fn every_match_contains_the_text_that_is_looked_for_first() {
    for (query, needle) in [
        ("report 2024", Some("report")),
        ("ab*long?er*c", Some("long")),
        ("*.pdf", Some(".pdf")),
        ("ext:rs", Some(".rs")),
        ("ext:toml ab", Some(".toml")),
        ("ext:rs;toml", None),
        ("!backup", None),
        ("*", None),
        (r"src\main", None),
        ("folder:", None),
        (r#""two words" x"#, Some("two words")),
    ] {
        assert_eq!(
            ParsedQuery::parse(query).needle().as_deref(),
            needle,
            "{query}"
        );
    }
}

#[test]
fn an_endless_query_is_cut_short() {
    let query = ParsedQuery::parse(&"path:é ".repeat(100_000));
    assert_eq!(query.terms.len(), 64);
    let query = ParsedQuery::parse(&format!("ext:{}", "é;".repeat(100_000)));
    assert!(query.extensions.len() < 1_500);
    let long = "wörd ".repeat(40);
    assert_eq!(ParsedQuery::parse(&long).terms.len(), 40);
}
