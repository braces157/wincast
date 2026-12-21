use super::snapshot::clip_utf8_prefix;
use super::translate::{store_cached_translation, translation_cache_key};
use super::*;
use crate::core::storage::Storage;
use crate::core::types::{PreviewContent, PreviewMetaRow};
use crate::extensions::ai_chat::AiBackend;
use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, mpsc};

#[test]
fn detects_scripts_accurately() {
    assert_eq!(
        detect_script("今天天气真不错，我们去吃饭吧"),
        DetectedScript::Chinese
    );
    assert_eq!(
        detect_script("お疲れ様です、明日の会議は10時からです"),
        DetectedScript::Japanese
    );
    assert_eq!(
        detect_script("안녕하세요 오늘 날씨가 좋네요"),
        DetectedScript::Korean
    );
    assert_eq!(
        detect_script("Hôm nay trời đẹp quá, đi ăn cơm nhé"),
        DetectedScript::Vietnamese
    );
    assert_eq!(detect_script("Привет, как дела?"), DetectedScript::Cyrillic);
    assert_eq!(
        detect_script("Hello world 123!"),
        DetectedScript::EnglishAscii
    );
    assert!(detect_script("今天天气真不错").is_likely_non_english());
    assert!(!detect_script("Hello world").is_likely_non_english());
}

#[test]
fn parses_google_gtx_json_response() {
    let payload = serde_json::json!([
        [
            [
                "The weather is really nice today, ",
                "今天天气真不错，",
                null,
                null,
                10
            ],
            ["let's go eat.", "我们去吃饭吧", null, null, 10]
        ],
        null,
        "zh-CN"
    ]);
    let parsed = parse_gtx_response(&payload).unwrap();
    assert_eq!(
        parsed.translated,
        "The weather is really nice today, let's go eat."
    );
    assert_eq!(parsed.detected_lang_code, "zh-CN");
    assert_eq!(parsed.detected_lang_name, "Chinese (Simplified)");
}

#[test]
fn cleans_text_and_joins_single_line() {
    let messy = "  hello\u{200B}   world \r\n\r\n\r\n  second\t line  \n";
    assert_eq!(clean_plain_text(messy), "hello world\n\nsecond line");
    assert_eq!(join_single_line(messy), "hello world second line");
}

#[test]
fn strips_tracking_url_params_only_when_present() {
    let dirty = "https://example.com/watch?v=abc123&utm_source=twitter&si=xyz&fbclid=999#t=10";
    assert_eq!(
        strip_tracking_params(dirty).as_deref(),
        Some("https://example.com/watch?v=abc123#t=10")
    );
    assert_eq!(
        strip_tracking_params("https://example.com/watch?v=abc123"),
        None
    );
    assert_eq!(strip_tracking_params("not a url"), None);
}

#[test]
fn sanitizes_ai_paste_output() {
    assert_eq!(
        sanitize_ai_paste_output("```text\nHello there\n```"),
        "Hello there"
    );
    assert_eq!(sanitize_ai_paste_output("\"Hello there\""), "Hello there");
    assert_eq!(sanitize_ai_paste_output("Line 1\nLine 2"), "Line 1\nLine 2");
}

#[test]
fn smart_ranks_foreign_vs_english_inputs() {
    let cfg = Arc::new(RwLock::new(AiConfig::for_backend(AiBackend::Ollama)));
    let provider = SmartPasteProvider::new(cfg);

    let zh_ctx = QueryContext {
        raw_query: "sp 今天天气真不错".into(),
        query: "今天天气真不错".into(),
        mode: ViewMode::SmartPaste,
        generation: 1,
        cancel_gen: Arc::new(AtomicU64::new(1)),
        prefs: Default::default(),
    };
    let mut zh_items = provider.query(&zh_ctx);
    zh_items.sort_by_key(|b| std::cmp::Reverse(b.score));
    assert_eq!(zh_items[0].id, ITEM_TRANSLATE_FAST);
    assert_eq!(zh_items[1].id, ITEM_TRANSLATE_AI);

    let en_ctx = QueryContext {
        raw_query: "sp   messy   text  ".into(),
        query: "  messy   text  ".into(),
        mode: ViewMode::SmartPaste,
        generation: 2,
        cancel_gen: Arc::new(AtomicU64::new(2)),
        prefs: Default::default(),
    };
    let mut en_items = provider.query(&en_ctx);
    en_items.sort_by_key(|b| std::cmp::Reverse(b.score));
    assert_eq!(en_items[0].id, ITEM_CLEAN_TEXT);
}

#[test]
fn executes_offline_transforms_into_paste_and_copy() {
    let cfg = Arc::new(RwLock::new(AiConfig::for_backend(AiBackend::Ollama)));
    let provider = SmartPasteProvider::new(cfg);
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let mut env = ExecEnv::new(0, storage, std::env::temp_dir());
    env.clipboard_text = Some("  hello   world \n line 2 ".into());

    let paste_out = provider.execute(ITEM_SINGLE_LINE, "paste", &env).unwrap();
    assert!(matches!(paste_out, ExecOutcome::PasteText(ref t) if t == "hello world line 2"));

    let copy_out = provider.execute(ITEM_CLEAN_TEXT, "copy", &env).unwrap();
    assert!(matches!(
        copy_out,
        ExecOutcome::CopyAndToast { ref text, .. } if text == "hello world\nline 2"
    ));
}

fn provider() -> SmartPasteProvider {
    SmartPasteProvider::new(Arc::new(RwLock::new(AiConfig::for_backend(
        AiBackend::Ollama,
    ))))
}

fn context(text: &str, generation: u64) -> QueryContext {
    QueryContext {
        raw_query: format!("sp {text}"),
        query: text.into(),
        mode: ViewMode::SmartPaste,
        generation,
        cancel_gen: Arc::new(AtomicU64::new(generation)),
        prefs: crate::core::types::SearchPrefs {
            clipboard_enabled: false,
            ..Default::default()
        },
    }
}

fn environment() -> ExecEnv {
    ExecEnv::new(
        0,
        Arc::new(Mutex::new(Storage::open_in_memory().unwrap())),
        std::env::temp_dir(),
    )
}

fn fast_preview(items: &[ResultItem]) -> (&str, &[PreviewMetaRow]) {
    let item = items.iter().find(|i| i.id == ITEM_TRANSLATE_FAST).unwrap();
    let PreviewContent::Rich { text, meta, .. } = &item.preview else {
        panic!("missing preview")
    };
    (text, meta)
}

#[test]
fn disabled_clipboard_shows_empty_state_and_accepts_typed_text() {
    let provider = provider();
    let items = provider.query(&context("  ", 1));
    assert!(fast_preview(&items).0.contains("empty"));
    let items = provider.query(&context("typed text", 2));
    assert_eq!(fast_preview(&items).0, "typed text");
}

#[test]
fn utf8_byte_limit_never_splits_a_character() {
    let full = "🦀".repeat(MAX_SMART_PASTE_SOURCE_BYTES / 4);
    assert_eq!(clip_utf8_prefix(&full, full.len()), (full.as_str(), false));
    let over = format!("a{full}");
    assert_eq!(
        clip_utf8_prefix(&over, full.len()),
        (&over[..full.len() - 3], true)
    );
}

#[test]
fn offline_execution_keeps_all_2049_characters() {
    let provider = provider();
    let text = "語".repeat(2049);
    provider.query(&context(&text, 1));
    assert!(
        matches!(provider.execute(ITEM_CLEAN_TEXT, "paste", &environment()).unwrap(),
        ExecOutcome::PasteText(out) if out == text)
    );
}

#[test]
fn fast_translation_rejects_8001_characters_before_network_access() {
    let text = "界".repeat(8001);
    let items = provider().query(&context(&text, 1));
    assert!(
        fast_preview(&items)
            .1
            .iter()
            .any(|r| r.value.contains("Too long"))
    );
    assert!(
        translate_to_english_cached(&text)
            .unwrap_err()
            .to_string()
            .contains("8000")
    );
}

#[test]
fn cached_fast_preview_and_execution_agree() {
    let provider = provider();
    let text = "prueba de caché";
    store_cached_translation(
        text,
        "en",
        &TranslationResult {
            translated: "cache test".into(),
            detected_lang_code: "es".into(),
            detected_lang_name: "Spanish".into(),
        },
    );
    let items = provider.query(&context(text, 1));
    let (preview, meta) = fast_preview(&items);
    assert!(meta.iter().any(|r| r.value.contains("Cached")));
    assert_eq!(preview, "cache test");
    assert!(
        matches!(provider.execute(ITEM_TRANSLATE_FAST,"paste",&environment()).unwrap(),
        ExecOutcome::PasteText(out) if out == preview)
    );
}

#[test]
fn empty_and_oversized_queries_never_execute_unrelated_clipboard_text() {
    let provider = provider();
    let mut env = environment();
    env.clipboard_text = Some("unrelated".into());
    provider.query_with_clipboard(&context("typed", 1), || {
        panic!("typed query read clipboard")
    });
    provider.query_with_clipboard(&context("", 2), || panic!("disabled clipboard read"));
    assert!(matches!(
        provider.execute(ITEM_CLEAN_TEXT, "paste", &env).unwrap(),
        ExecOutcome::Toast(_)
    ));
    let large = "a".repeat(MAX_SMART_PASTE_SOURCE_BYTES + 1);
    provider.query_with_clipboard(&context(&large, 3), || {
        panic!("oversized query read clipboard")
    });
    assert!(
        provider
            .execute(ITEM_CLEAN_TEXT, "paste", &env)
            .unwrap_err()
            .to_string()
            .contains("256 KiB")
    );
    let mut ctx = context("", 4);
    ctx.prefs.clipboard_enabled = true;
    let items = provider.query_with_clipboard(&ctx, || Some("captured".into()));
    let (preview, meta) = fast_preview(&items);
    assert_eq!(preview, "captured");
    assert!(!meta.iter().any(|r| r.value.contains("Translating")));
    assert!(
        matches!(provider.execute(ITEM_CLEAN_TEXT, "paste", &env).unwrap(), ExecOutcome::PasteText(text) if text == "captured")
    );
    provider.query_with_clipboard(&ctx, || Some(large));
    assert!(provider.execute(ITEM_CLEAN_TEXT, "paste", &env).is_err());
}

#[test]
fn late_clipboard_read_cannot_replace_newer_generation() {
    let provider = provider();
    let mut old = context("", 1);
    old.prefs.clipboard_enabled = true;
    let (started, wait_started) = mpsc::channel();
    let (finish, wait_finish) = mpsc::channel();
    std::thread::scope(|scope| {
        let provider = &provider;
        let pending = scope.spawn(move || {
            provider.query_with_clipboard(&old, || {
                started.send(()).unwrap();
                wait_finish.recv().unwrap();
                Some("stale".into())
            })
        });
        wait_started.recv().unwrap();
        provider.query(&context("latest", 2));
        finish.send(()).unwrap();
        assert!(pending.join().unwrap().is_empty());
    });
    assert!(
        matches!(provider.execute(ITEM_CLEAN_TEXT, "paste", &environment()).unwrap(),
        ExecOutcome::PasteText(text) if text == "latest")
    );
}

#[test]
fn translation_worker_and_ai_receive_original_input_across_preview_boundary() {
    let text = "長".repeat(2049);
    let items = provider().query(&context(&text, 1));
    let (worker_input, meta) = fast_preview(&items);
    assert!(meta.iter().any(|r| r.value.contains("Translating")));
    assert_eq!(worker_input, text);
    for id in [ITEM_TRANSLATE_AI, ITEM_FIX_GRAMMAR, ITEM_SUMMARIZE] {
        let out = transform(
            id,
            &text,
            |_| panic!("unexpected fast translation"),
            |_, body| Ok(body.to_owned()),
        )
        .unwrap();
        assert_eq!(out, text);
    }
    let translated = "x".repeat(2049);
    store_cached_translation(
        &text,
        "en",
        &TranslationResult {
            translated: translated.clone(),
            detected_lang_code: "ja".into(),
            detected_lang_name: "Japanese".into(),
        },
    );
    let cached = provider().query(&context(&text, 1));
    assert_eq!(fast_preview(&cached).0, translated);
}

#[test]
fn fast_limit_never_sends_to_either_backend_or_reuses_prefix_cache() {
    let text = "あ".repeat(8001);
    assert!(translation_cache_key(&text, "en").is_none());
    assert!(
        transform(
            ITEM_TRANSLATE_FAST,
            &text,
            |_| panic!("unexpected network request"),
            |_, _| panic!("unexpected fallback")
        )
        .is_err()
    );
}

#[test]
fn network_failure_falls_back_with_full_input_or_reports_original_error() {
    let text = "é".repeat(2049);
    let offline = |body: &str| {
        assert_eq!(body, text);
        Err(anyhow!("network unavailable"))
    };
    let fallback = transform(ITEM_TRANSLATE_FAST, &text, offline, |_, body| {
        Ok(body.to_owned())
    })
    .unwrap();
    assert_eq!(fallback, text);
    let error = transform(ITEM_TRANSLATE_FAST, &text, offline, |_, _| {
        Err(anyhow!("AI unavailable"))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "network unavailable");
}

#[test]
fn execute_uses_snapshot_bound_to_selected_query_generation() {
    let provider = provider();
    let first_ctx = context("  first   payload  ", 10);
    let second_ctx = context("second payload", 11);

    assert!(!provider.query(&first_ctx).is_empty());
    assert!(!provider.query(&second_ctx).is_empty());

    let first_env = environment().with_query_generation(10);
    let outcome = provider
        .execute(ITEM_CLEAN_TEXT, "paste", &first_env)
        .unwrap();
    assert!(matches!(outcome, ExecOutcome::PasteText(ref text) if text == "first payload"));

    let stale_env = environment().with_query_generation(999);
    assert!(
        provider
            .execute(ITEM_CLEAN_TEXT, "paste", &stale_env)
            .is_err()
    );
}
