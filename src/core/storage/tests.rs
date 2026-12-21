use super::*;
use std::path::PathBuf;

#[test]
fn wal_mode_and_default_quicklinks() {
    let dir = std::env::temp_dir().join(format!("wincast_wal_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let db = dir.join("test.db");
    let _ = std::fs::remove_file(&db);
    let storage = Storage::open(&db).unwrap();
    assert_eq!(storage.journal_mode().unwrap().to_lowercase(), "wal");
    let qls = storage.list_quicklinks().unwrap();
    assert!(
        ["gh", "g", "mdn"]
            .iter()
            .all(|kw| qls.iter().any(|q| q.keyword == *kw))
    );
    drop(storage);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn init_scrubs_legacy_payloads_and_direct_writes_are_safe() {
    let s = Storage::open_in_memory().unwrap();
    for key in [
        "util:copy:Password1!",
        "util:secret:private",
        "ai:ask:private",
        "script:x::arg=private",
    ] {
        s.conn
            .execute("INSERT INTO frecency VALUES (?1, 1, 100)", [key])
            .unwrap();
        s.record_launch_at(key, 101).unwrap();
    }
    s.record_launch_at("app:keep", 101).unwrap();
    s.init().unwrap();
    let scores = s.all_frecency_scores(101).unwrap();
    assert_eq!(scores.len(), 3);
    for key in ["app:keep", "ai:ask", "script:x"] {
        assert_eq!(scores[key], 1.0);
    }
}

#[test]
fn same_second_recopy_then_new_item_retains_newest() {
    let s = Storage::open_in_memory().unwrap();
    let now = now_epoch_secs() + 60;
    let text = |value| {
        s.upsert_clipboard_text_at_with_limit(value, now, 1)
            .unwrap()
            .0
    };
    let first = text("a");
    assert_eq!(text("a"), first);
    let newest = text("b");
    assert_eq!(s.list_clipboard(1).unwrap()[0].id, newest);
    assert!(s.get_clipboard(first).unwrap().is_none());
    assert_eq!(text("b"), newest);
    let image = || {
        s.upsert_clipboard_image_with_limit("img", "img.png", "preview", 1)
            .unwrap()
            .0
    };
    let image_id = image();
    assert_eq!(s.list_clipboard(1).unwrap()[0].id, image_id);
    assert_eq!(image(), image_id);
    let files = || {
        s.upsert_clipboard_files_with_source("paths", &[PathBuf::from("a")], None, 1)
            .unwrap()
    };
    let (file_id, removed) = files();
    assert_eq!(removed, ["img.png"]);
    assert_eq!(files().0, file_id);
    let last = text("c");
    assert_eq!(s.list_clipboard(1).unwrap()[0].id, last);
}

#[test]
fn frecency_decay_and_clipboard_dedup_pruning() {
    let s = Storage::open_in_memory().unwrap();
    let now = 1_700_000_000;
    for _ in 0..5 {
        s.record_launch_at("app:old", now - 60 * 86_400).unwrap();
    }
    for _ in 0..2 {
        s.record_launch_at("app:recent", now - 3600).unwrap();
    }
    assert!(
        s.frecency_score("app:recent", now).unwrap() > s.frecency_score("app:old", now).unwrap()
    );

    let (pinned_id, _) = s.upsert_clipboard_text_at("keep pinned", 1).unwrap();
    assert!(s.toggle_clipboard_pin(pinned_id).unwrap());
    let (d1, _) = s.upsert_clipboard_text_at("dup", 10).unwrap();
    let (d2, _) = s.upsert_clipboard_text_at("dup", 999).unwrap();
    assert_eq!(
        (d1, s.get_clipboard(d1).unwrap().unwrap().last_copied_at),
        (d2, 999)
    );

    for i in 0..520 {
        s.upsert_clipboard_text_at(&format!("item {i}"), 1_000 + i as i64)
            .unwrap();
    }
    let all = s.list_clipboard(600).unwrap();
    assert_eq!(all.len(), CLIPBOARD_MAX_UNPINNED + 1);
    assert_eq!(
        (all[0].id, all[0].pinned, all[1].text_content.as_deref()),
        (pinned_id, true, Some("item 519"))
    );
}

#[test]
fn snippet_import_rolls_back_on_second_insert_failure() {
    let s = Storage::open_in_memory().unwrap();
    s.conn
        .execute_batch(
            "CREATE TRIGGER fail_second BEFORE INSERT ON snippets WHEN NEW.id = 'second'
         BEGIN SELECT RAISE(ABORT, 'second insert failed'); END;",
        )
        .unwrap();
    let result = s.import_snippets_json(
        r#"[
        {"id":"first","keyword":"a","name":"First","body":"one"},
        {"id":"second","keyword":"b","name":"Second","body":"two"}
    ]"#,
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("second insert failed")
    );
    assert!(s.list_snippets().unwrap().is_empty());
}

#[test]
fn quicklink_url_encoding_and_snippet_expansion_roundtrip() {
    let url = expand_quicklink(
        "https://github.com/search?q={query}",
        "rust & slint/1.19 + c#",
    );
    assert_eq!(
        url,
        "https://github.com/search?q=rust%20%26%20slint%2F1.19%20%2B%20c%23"
    );

    let exp = expand_snippet(
        "{date} {time} {datetime} clip={clipboard} id={uuid}",
        Some("ABC"),
    );
    assert!(exp.contains("clip=ABC") && !exp.contains("{date}") && !exp.contains("{uuid}"));
    assert_eq!(exp.rsplit("id=").next().unwrap().len(), 36);

    let s = Storage::open_in_memory().unwrap();
    let snip = Snippet {
        id: "s1".into(),
        keyword: ";sig".into(),
        name: "Sig".into(),
        body: "Hi {date}".into(),
    };
    s.upsert_snippet(&snip).unwrap();
    let s2 = Storage::open_in_memory().unwrap();
    assert_eq!(
        s2.import_snippets_json(&s.export_snippets_json().unwrap())
            .unwrap(),
        1
    );
    assert_eq!(s2.list_snippets().unwrap(), vec![snip]);
}

#[test]
fn settings_delete_clear_frecency_and_dynamic_clipboard_limit() {
    let mut s = Storage::open_in_memory().unwrap();
    s.set_setting("k1", "v1").unwrap();
    assert_eq!(s.get_setting("k1").unwrap().as_deref(), Some("v1"));
    s.delete_setting("k1").unwrap();
    assert_eq!(s.get_setting("k1").unwrap(), None);

    s.record_launch_at("app:a", 1_700_000_000).unwrap();
    assert!(!s.all_frecency_scores(1_700_000_000).unwrap().is_empty());
    s.clear_frecency().unwrap();
    assert!(s.all_frecency_scores(1_700_000_000).unwrap().is_empty());

    let (pin_id, _) = s.upsert_clipboard_image("h_pin", "pin.png", "Pin").unwrap();
    s.toggle_clipboard_pin(pin_id).unwrap();
    for i in 0..5 {
        s.upsert_clipboard_text_with_limit(&format!("t{i}"), 3)
            .unwrap();
    }
    assert_eq!(s.list_clipboard(20).unwrap().len(), 4);

    s.set_clipboard_limit(2).unwrap();
    assert_eq!(s.clipboard_limit(), 2);
    assert_eq!(s.list_clipboard(20).unwrap().len(), 3);

    let cleared_imgs = s.clear_clipboard_history().unwrap();
    assert_eq!(cleared_imgs, vec!["pin.png".to_string()]);
    assert!(s.list_clipboard(20).unwrap().is_empty());
}

#[test]
fn clipboard_source_app_migration_files_search_touch_and_orphan_cleanup() {
    let dir = std::env::temp_dir().join(format!("wincast_clip_mig_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("legacy.db");

    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE clipboard_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT, hash TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
                text_content TEXT, image_path TEXT, preview_text TEXT NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, last_copied_at INTEGER NOT NULL
            );
            INSERT INTO clipboard_history (hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at)
            VALUES ('legacy1', 'text', 'old value', NULL, 'old value', 0, 100, 100);",
        )
        .unwrap();
    }

    let s = Storage::open(&db).unwrap();
    let migrated = s.list_clipboard(10).unwrap();
    assert_eq!(migrated.len(), 1);
    assert_eq!(migrated[0].source_app, None);

    let (t_id, _) = s
        .upsert_clipboard_text_with_source("100% pure_rust snippet", Some("Code"), 50)
        .unwrap();
    assert_eq!(
        s.get_clipboard(t_id)
            .unwrap()
            .unwrap()
            .source_app
            .as_deref(),
        Some("Code")
    );

    let keep_png = dir.join("keep.png");
    let orphan_png = dir.join("orphan.png");
    let note_txt = dir.join("readme.txt");
    std::fs::write(&keep_png, b"png").unwrap();
    std::fs::write(&orphan_png, b"png").unwrap();
    std::fs::write(&note_txt, b"txt").unwrap();

    let (img_id, _) = s
        .upsert_clipboard_image_with_source(
            "img_h1",
            &keep_png.to_string_lossy(),
            "Image 100x100",
            Some("SnippingTool"),
            50,
        )
        .unwrap();
    assert_eq!(
        s.get_clipboard(img_id)
            .unwrap()
            .unwrap()
            .source_app
            .as_deref(),
        Some("SnippingTool")
    );

    let (f1_id, _) = s
        .upsert_clipboard_files_with_source(
            "files_h1",
            &[PathBuf::from(r"C:\Docs\report.pdf")],
            Some("Explorer"),
            50,
        )
        .unwrap();
    let f1 = s.get_clipboard(f1_id).unwrap().unwrap();
    assert_eq!(f1.kind, "files");
    assert_eq!(f1.preview_text, "report.pdf");
    assert_eq!(f1.text_content.as_deref(), Some(r"C:\Docs\report.pdf"));

    let (f2_id, _) = s
        .upsert_clipboard_files_with_source(
            "files_h2",
            &[
                PathBuf::from(r"C:\Docs\a.txt"),
                PathBuf::from(r"C:\Docs\b.txt"),
                PathBuf::from(r"C:\Docs\c.txt"),
            ],
            Some("Explorer"),
            50,
        )
        .unwrap();
    let f2 = s.get_clipboard(f2_id).unwrap().unwrap();
    assert_eq!(f2.preview_text, "a.txt (+2 more)");

    let legacy_id = migrated[0].id;
    s.touch_clipboard_entry(legacy_id).unwrap();
    assert!(s.get_clipboard(legacy_id).unwrap().unwrap().last_copied_at > 100);

    assert_eq!(s.search_clipboard("", 50).unwrap().len(), 5);
    let by_app = s.search_clipboard("snippingtool", 50).unwrap();
    assert_eq!(by_app.len(), 1);
    assert_eq!(by_app[0].id, img_id);
    let escaped = s.search_clipboard("100% pure_rust", 50).unwrap();
    assert_eq!(escaped.len(), 1);
    assert_eq!(escaped[0].id, t_id);
    assert!(s.search_clipboard("100X pureXrust", 50).unwrap().is_empty());

    let removed = s.cleanup_orphaned_clipboard_images(&dir).unwrap();
    assert_eq!(removed, 1);
    assert!(keep_png.exists());
    assert!(!orphan_png.exists());
    assert!(note_txt.exists());

    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prune_expired_clipboard_at_respects_ttl_and_pins() {
    let s = Storage::open_in_memory().unwrap();
    let now = 1_700_000_000i64;
    let day = 86_400i64;

    let (old_text_id, _) = s
        .upsert_clipboard_text_at("old text", now - 40 * day)
        .unwrap();
    let (recent_text_id, _) = s
        .upsert_clipboard_text_at("recent text", now - 5 * day)
        .unwrap();
    let (old_pinned_id, _) = s
        .upsert_clipboard_text_at("old pinned", now - 90 * day)
        .unwrap();
    assert!(s.toggle_clipboard_pin(old_pinned_id).unwrap());

    let (old_img_id, _) = s
        .upsert_clipboard_image("img_old", "old_expired.png", "Old img")
        .unwrap();
    s.conn
        .execute(
            "UPDATE clipboard_history SET last_copied_at = ?1 WHERE id = ?2",
            params![now - 31 * day, old_img_id],
        )
        .unwrap();
    let (recent_img_id, _) = s
        .upsert_clipboard_image("img_new", "recent.png", "Recent img")
        .unwrap();
    s.conn
        .execute(
            "UPDATE clipboard_history SET last_copied_at = ?1 WHERE id = ?2",
            params![now - 10 * day, recent_img_id],
        )
        .unwrap();

    assert!(s.prune_expired_clipboard_at(0, now).unwrap().is_empty());
    assert_eq!(s.list_clipboard(20).unwrap().len(), 5);

    let pruned_paths = s.prune_expired_clipboard_at(30, now).unwrap();
    assert_eq!(pruned_paths, vec!["old_expired.png".to_string()]);
    assert!(s.get_clipboard(old_text_id).unwrap().is_none());
    assert!(s.get_clipboard(old_img_id).unwrap().is_none());
    assert!(s.get_clipboard(recent_text_id).unwrap().is_some());
    assert!(s.get_clipboard(recent_img_id).unwrap().is_some());
    assert!(s.get_clipboard(old_pinned_id).unwrap().is_some());
}

#[test]
fn prune_clipboard_images_to_budget_prunes_oldest_unpinned_only() {
    let dir = std::env::temp_dir().join(format!("wincast_img_budget_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let p_pinned = dir.join("pinned.png");
    let p1 = dir.join("img1_oldest.png");
    let p2 = dir.join("img2_mid.png");
    let p3 = dir.join("img3_newest.png");
    std::fs::write(&p_pinned, vec![0u8; 500]).unwrap();
    std::fs::write(&p1, vec![1u8; 400]).unwrap();
    std::fs::write(&p2, vec![2u8; 400]).unwrap();
    std::fs::write(&p3, vec![3u8; 400]).unwrap();

    let s = Storage::open_in_memory().unwrap();
    let (pin_id, _) = s
        .upsert_clipboard_image("hp", &p_pinned.to_string_lossy(), "Pinned")
        .unwrap();
    assert!(s.toggle_clipboard_pin(pin_id).unwrap());

    let (id1, _) = s
        .upsert_clipboard_image("h1", &p1.to_string_lossy(), "Img 1")
        .unwrap();
    let (id2, _) = s
        .upsert_clipboard_image("h2", &p2.to_string_lossy(), "Img 2")
        .unwrap();
    let (id3, _) = s
        .upsert_clipboard_image("h3", &p3.to_string_lossy(), "Img 3")
        .unwrap();
    s.conn
        .execute(
            "UPDATE clipboard_history SET last_copied_at = 100 WHERE id = ?1",
            params![id1],
        )
        .unwrap();
    s.conn
        .execute(
            "UPDATE clipboard_history SET last_copied_at = 200 WHERE id = ?1",
            params![id2],
        )
        .unwrap();
    s.conn
        .execute(
            "UPDATE clipboard_history SET last_copied_at = 300 WHERE id = ?1",
            params![id3],
        )
        .unwrap();

    assert!(s.prune_clipboard_images_to_budget(0).unwrap().is_empty());

    let removed = s.prune_clipboard_images_to_budget(900).unwrap();
    assert_eq!(removed, vec![p1.to_string_lossy().into_owned()]);
    assert!(s.get_clipboard(id1).unwrap().is_none());
    assert!(s.get_clipboard(id2).unwrap().is_some());
    assert!(s.get_clipboard(id3).unwrap().is_some());
    assert!(s.get_clipboard(pin_id).unwrap().is_some());

    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn auto_vacuum_incremental_and_reclaim_space() {
    let dir = std::env::temp_dir().join(format!("wincast_vacuum_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let fresh_db = dir.join("fresh.db");
    let fresh = Storage::open(&fresh_db).unwrap();
    let av_fresh: i64 = fresh
        .conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap();
    assert_eq!(av_fresh, 2);
    fresh.reclaim_space().unwrap();
    drop(fresh);

    let legacy_db = dir.join("legacy.db");
    {
        let conn = Connection::open(&legacy_db).unwrap();
        conn.execute_batch(
            "PRAGMA auto_vacuum = NONE;
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO settings (key, value) VALUES ('k', 'v');",
        )
        .unwrap();
        let av_before: i64 = conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap();
        assert_eq!(av_before, 0);
    }

    let upgraded = Storage::open(&legacy_db).unwrap();
    let av_after: i64 = upgraded
        .conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap();
    assert_eq!(av_after, 2);
    upgraded.reclaim_space().unwrap();
    assert_eq!(upgraded.get_setting("k").unwrap().as_deref(), Some("v"));

    drop(upgraded);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quicklink_arguments_are_excluded_from_frecency_and_scrubbed_on_init() {
    let s = Storage::open_in_memory().unwrap();
    s.record_launch("quicklink:gh\x1fsecret query").unwrap();
    assert_eq!(
        s.frecency_stats("quicklink:gh").unwrap().map(|(n, _)| n),
        Some(1)
    );
    assert_eq!(
        s.frecency_stats("quicklink:gh\x1fsecret query").unwrap(),
        None
    );

    s.conn
        .execute(
            "INSERT INTO frecency (item_key, launches, last_used_epoch) VALUES (?1, 3, 100)",
            params!["quicklink:legacy\x1fprivate"],
        )
        .unwrap();
    s.init().unwrap();
    assert_eq!(
        s.frecency_stats("quicklink:legacy\x1fprivate").unwrap(),
        None
    );
}

#[test]
fn clipboard_upsert_reconciles_kind_on_hash_collision() {
    let s = Storage::open_in_memory().unwrap();
    let text = "files:\nc:\\foo";
    let (id1, _) = s.upsert_clipboard_text_with_source(text, None, 10).unwrap();
    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    let (id2, _) = s
        .upsert_clipboard_files_with_source(&hash, &[PathBuf::from(r"C:\foo")], None, 10)
        .unwrap();
    assert_eq!(id1, id2);
    let row = s.get_clipboard(id1).unwrap().unwrap();
    assert_eq!(row.kind, "files");
    assert_eq!(row.preview_text, "foo");
}
