use super::detect_script;
use anyhow::{Context, Result, anyhow};
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const TRANSLATE_CACHE_CAP: usize = 128;
const TRANSLATE_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;
const GTX_ENDPOINT: &str = "https://translate.googleapis.com/translate_a/single";
pub(super) const MAX_TRANSLATE_CHARS: usize = 8_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationResult {
    pub translated: String,
    pub detected_lang_code: String,
    pub detected_lang_name: String,
}

type TranslationCacheKey = ([u8; 32], String);

struct TranslationCache {
    entries: LruCache<TranslationCacheKey, TranslationResult>,
    total_bytes: usize,
}

fn translation_cache() -> &'static Mutex<TranslationCache> {
    static CACHE: OnceLock<Mutex<TranslationCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(TranslationCache {
            entries: LruCache::new(
                NonZeroUsize::new(TRANSLATE_CACHE_CAP).expect("non-zero cache capacity"),
            ),
            total_bytes: 0,
        })
    })
}

pub(super) fn translation_cache_key(text: &str, target_lang: &str) -> Option<TranslationCacheKey> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if exceeds_translate_limit(trimmed) {
        return None;
    }
    let hash = blake3::hash(trimmed.as_bytes());
    Some((*hash.as_bytes(), target_lang.to_ascii_lowercase()))
}

pub fn lookup_cached_translation(text: &str, target_lang: &str) -> Option<TranslationResult> {
    let key = translation_cache_key(text, target_lang)?;
    let mut guard = translation_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.entries.get(&key).cloned()
}

pub(super) fn store_cached_translation(text: &str, target_lang: &str, result: &TranslationResult) {
    let Some(key) = translation_cache_key(text, target_lang) else {
        return;
    };
    let entry_bytes = result.translated.len();
    if entry_bytes > TRANSLATE_CACHE_MAX_BYTES {
        return;
    }
    let mut guard = translation_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(old) = guard.entries.pop(&key) {
        guard.total_bytes = guard.total_bytes.saturating_sub(old.translated.len());
    }
    while guard.entries.len() >= TRANSLATE_CACHE_CAP {
        let Some((_, evicted)) = guard.entries.pop_lru() else {
            break;
        };
        guard.total_bytes = guard.total_bytes.saturating_sub(evicted.translated.len());
    }
    while guard.total_bytes.saturating_add(entry_bytes) > TRANSLATE_CACHE_MAX_BYTES {
        let Some((_, evicted)) = guard.entries.pop_lru() else {
            break;
        };
        guard.total_bytes = guard.total_bytes.saturating_sub(evicted.translated.len());
    }
    guard.total_bytes = guard.total_bytes.saturating_add(entry_bytes);
    guard.entries.put(key, result.clone());
}

pub fn clear_translation_cache() {
    let mut guard = translation_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.entries.clear();
    guard.total_bytes = 0;
}

fn exceeds_translate_limit(text: &str) -> bool {
    text.chars().nth(MAX_TRANSLATE_CHARS).is_some()
}

pub fn translate_to_english_cached(text: &str) -> Result<TranslationResult> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Nothing to translate"));
    }
    validate_translate_length(trimmed)?;
    if let Some(hit) = lookup_cached_translation(trimmed, "en") {
        return Ok(hit);
    }
    let res = translate_via_gtx(trimmed, "en")?;
    store_cached_translation(trimmed, "en", &res);
    Ok(res)
}

pub(super) fn validate_translate_length(text: &str) -> Result<()> {
    if exceeds_translate_limit(text) {
        return Err(anyhow!(
            "Text exceeds the {MAX_TRANSLATE_CHARS}-character fast translation limit; shorten it or use AI translate"
        ));
    }
    Ok(())
}

fn translate_via_gtx(text: &str, target_lang: &str) -> Result<TranslationResult> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_response(Some(Duration::from_secs(15)))
            .build(),
    );

    let mut response = agent
        .post(GTX_ENDPOINT)
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
        .send_form([
            ("client", "gtx"),
            ("sl", "auto"),
            ("tl", target_lang),
            ("dt", "t"),
            ("q", text),
        ])
        .context("Google Translate request failed")?;

    let json: serde_json::Value = response
        .body_mut()
        .read_json()
        .context("Failed to parse Google Translate JSON")?;

    let mut parsed = parse_gtx_response(&json)?;
    let script = detect_script(text);
    if script.is_likely_non_english()
        && matches!(
            parsed.detected_lang_code.to_ascii_lowercase().as_str(),
            "" | "auto" | "en"
        )
    {
        parsed.detected_lang_name = script.display_name().to_string();
    }
    Ok(parsed)
}

pub fn parse_gtx_response(json: &serde_json::Value) -> Result<TranslationResult> {
    let segments = json
        .get(0)
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("Unexpected translate response format"))?;

    let mut translated = String::new();
    for seg in segments {
        if let Some(chunk) = seg.get(0).and_then(|v| v.as_str()) {
            translated.push_str(chunk);
        }
    }
    let translated = translated.trim().to_string();
    if translated.is_empty() {
        return Err(anyhow!("Translate returned empty text"));
    }

    let code = json
        .get(2)
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .trim()
        .to_string();
    let name = language_display_name(&code);

    Ok(TranslationResult {
        translated,
        detected_lang_code: code,
        detected_lang_name: name,
    })
}

pub fn language_display_name(code: &str) -> String {
    match code.to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" => "Chinese (Simplified)".into(),
        "zh-tw" | "zh-hant" => "Chinese (Traditional)".into(),
        "ja" => "Japanese".into(),
        "ko" => "Korean".into(),
        "vi" => "Vietnamese".into(),
        "en" => "English".into(),
        "es" => "Spanish".into(),
        "fr" => "French".into(),
        "de" => "German".into(),
        "it" => "Italian".into(),
        "pt" | "pt-br" | "pt-pt" => "Portuguese".into(),
        "ru" => "Russian".into(),
        "ar" => "Arabic".into(),
        "th" => "Thai".into(),
        "id" => "Indonesian".into(),
        "ms" => "Malay".into(),
        "hi" => "Hindi".into(),
        "nl" => "Dutch".into(),
        "pl" => "Polish".into(),
        "tr" => "Turkish".into(),
        "uk" => "Ukrainian".into(),
        "auto" | "" => "Auto-detected".into(),
        other => other.to_ascii_uppercase(),
    }
}
