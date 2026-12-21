use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, OnceLock, RwLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use lru::LruCache;

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, PreviewMetaRow, QueryContext,
    ResultItem, ViewMode,
};
use crate::extensions::ai_chat::{AiConfig, AiStreamEvent, start_stream};
use crate::providers::Provider;

pub const ITEM_TRANSLATE_FAST: &str = "sp:translate_fast";
pub const ITEM_TRANSLATE_AI: &str = "sp:translate_ai";
pub const ITEM_CLEAN_TEXT: &str = "sp:clean";
pub const ITEM_SINGLE_LINE: &str = "sp:single_line";
pub const ITEM_CLEAN_URL: &str = "sp:clean_url";
pub const ITEM_FIX_GRAMMAR: &str = "sp:grammar";
pub const ITEM_SUMMARIZE: &str = "sp:summarize";

const TRANSLATE_CACHE_CAP: usize = 128;
const TRANSLATE_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;
const GTX_ENDPOINT: &str = "https://translate.googleapis.com/translate_a/single";
const MAX_TRANSLATE_CHARS: usize = 8_000;
pub const MAX_SMART_PASTE_SOURCE_BYTES: usize = 256 * 1024;
const PREVIEW_TEXT_CHARS: usize = 2048;
const AI_TRANSFORM_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_AI_RESPONSE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationResult {
    pub translated: String,
    pub detected_lang_code: String,
    pub detected_lang_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedScript {
    Chinese,
    Japanese,
    Korean,
    Vietnamese,
    Cyrillic,
    Arabic,
    Thai,
    NonAsciiOther,
    EnglishAscii,
}

impl DetectedScript {
    pub fn is_likely_non_english(self) -> bool {
        !matches!(self, Self::EnglishAscii)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Chinese => "Chinese (CJK)",
            Self::Japanese => "Japanese",
            Self::Korean => "Korean",
            Self::Vietnamese => "Vietnamese",
            Self::Cyrillic => "Cyrillic",
            Self::Arabic => "Arabic",
            Self::Thai => "Thai",
            Self::NonAsciiOther => "Non-English (Auto)",
            Self::EnglishAscii => "English",
        }
    }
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

fn translation_cache_key(text: &str, target_lang: &str) -> Option<TranslationCacheKey> {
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

fn store_cached_translation(text: &str, target_lang: &str, result: &TranslationResult) {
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

fn validate_translate_length(text: &str) -> Result<()> {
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

pub fn detect_script(text: &str) -> DetectedScript {
    let mut has_cjk = false;
    let mut has_kana = false;
    let mut has_hangul = false;
    let mut has_cyrillic = false;
    let mut has_arabic = false;
    let mut has_thai = false;
    let mut has_vietnamese = false;
    let mut has_other_non_ascii_letter = false;

    for ch in text.chars() {
        if ch.is_ascii() {
            continue;
        }
        match ch as u32 {
            0x3040..=0x30FF | 0x31F0..=0x31FF => has_kana = true,
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => has_hangul = true,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF => has_cjk = true,
            0x0400..=0x04FF => has_cyrillic = true,
            0x0600..=0x06FF => has_arabic = true,
            0x0E00..=0x0E7F => has_thai = true,
            _ if is_vietnamese_char(ch) => has_vietnamese = true,
            _ if ch.is_alphabetic() => has_other_non_ascii_letter = true,
            _ => {}
        }
    }

    if has_kana {
        DetectedScript::Japanese
    } else if has_hangul {
        DetectedScript::Korean
    } else if has_cjk {
        DetectedScript::Chinese
    } else if has_vietnamese {
        DetectedScript::Vietnamese
    } else if has_cyrillic {
        DetectedScript::Cyrillic
    } else if has_arabic {
        DetectedScript::Arabic
    } else if has_thai {
        DetectedScript::Thai
    } else if has_other_non_ascii_letter {
        DetectedScript::NonAsciiOther
    } else {
        DetectedScript::EnglishAscii
    }
}

fn is_vietnamese_char(ch: char) -> bool {
    matches!(
        ch,
        'ă' | 'Ă'
            | 'â'
            | 'Â'
            | 'đ'
            | 'Đ'
            | 'ê'
            | 'Ê'
            | 'ô'
            | 'Ô'
            | 'ơ'
            | 'Ơ'
            | 'ư'
            | 'Ư'
            | '\u{1EA0}'..='\u{1EF9}'
    )
}

pub fn clean_plain_text(text: &str) -> String {
    let stripped: String = text
        .chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}'
            )
        })
        .collect();
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    let mut prev_blank = false;
    for raw_line in normalized.lines() {
        let collapsed: String = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            if !lines.is_empty() && !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(collapsed);
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

pub fn join_single_line(text: &str) -> String {
    join_cleaned_single_line(&clean_plain_text(text))
}

fn join_cleaned_single_line(cleaned: &str) -> String {
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

const TRACKING_PARAMS: &[&str] = &[
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_term",
    "utm_content",
    "utm_id",
    "fbclid",
    "gclid",
    "dclid",
    "msclkid",
    "mc_cid",
    "mc_eid",
    "igshid",
    "si",
    "spm",
    "ref_src",
    "ref_url",
    "feature",
];

pub fn strip_tracking_params(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !(starts_with_ignore_ascii_case(trimmed, "http://")
        || starts_with_ignore_ascii_case(trimmed, "https://"))
    {
        return None;
    }
    if trimmed.contains(char::is_whitespace) {
        return None;
    }
    let (before_frag, frag) = match trimmed.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (trimmed, None),
    };
    let (base, query) = before_frag.split_once('?')?;

    let mut kept = Vec::new();
    let mut removed_any = false;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
        if TRACKING_PARAMS.contains(&key.as_str()) || key.starts_with("utm_") {
            removed_any = true;
        } else {
            kept.push(pair);
        }
    }
    if !removed_any {
        return None;
    }

    let mut out = base.to_string();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    Some(out)
}

pub fn sanitize_ai_paste_output(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip a single wrapping markdown code fence if the model emitted one
    if s.starts_with("```")
        && s.ends_with("```")
        && s.len() >= 6
        && let Some(first_nl) = s.find('\n')
    {
        let inner = &s[first_nl + 1..s.len() - 3];
        s = inner.trim().to_string();
    }
    // Strip matching straight quotes only if the entire output is a single quoted line
    if !s.contains('\n')
        && s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('“') && s.ends_with('”')))
    {
        let mut chars = s.chars();
        chars.next();
        chars.next_back();
        s = chars.as_str().trim().to_string();
    }
    s
}

fn run_ai_transform_blocking(
    config: &AiConfig,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<String> {
    let mut cfg = config.clone();
    cfg.system_prompt = Some(system_prompt.to_string());

    let (tx, rx) = mpsc::channel::<AiStreamEvent>();
    let handle = start_stream(
        cfg,
        user_prompt.to_string(),
        Box::new(move |ev| {
            let _ = tx.send(ev);
        }),
    );

    let deadline = Instant::now() + AI_TRANSFORM_TIMEOUT;
    let mut buf = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            handle.cancel();
            return Err(anyhow!("AI request timed out after 45 seconds"));
        }
        match rx.recv_timeout(remaining) {
            Ok(AiStreamEvent::Delta(d)) => {
                if buf.len().saturating_add(d.len()) > MAX_AI_RESPONSE_BYTES {
                    handle.cancel();
                    return Err(anyhow!("AI response exceeded the 512 KiB limit"));
                }
                buf.push_str(&d);
            }
            Ok(AiStreamEvent::Done) => break,
            Ok(AiStreamEvent::Error(e)) => return Err(anyhow!(e)),
            Ok(AiStreamEvent::Cancelled) => return Err(anyhow!("AI request cancelled")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                handle.cancel();
                return Err(anyhow!("AI request timed out after 45 seconds"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                handle.cancel();
                return Err(anyhow!("AI stream ended before completion"));
            }
        }
    }
    let cleaned = sanitize_ai_paste_output(&buf);
    if cleaned.is_empty() {
        return Err(anyhow!("AI returned empty text"));
    }
    Ok(cleaned)
}

fn clip_utf8_prefix(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn preview_text(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(PREVIEW_TEXT_CHARS).collect();
    if chars.next().is_some() && out.pop().is_some() {
        out.push('…');
    }
    out
}

#[derive(Clone)]
enum SourceSnapshot {
    Empty,
    Oversized { prefix: Arc<str> },
    Ready { text: Arc<str> },
}

impl SourceSnapshot {
    fn capture(raw: &str) -> Self {
        let (text, truncated) = clip_utf8_prefix(raw.trim(), MAX_SMART_PASTE_SOURCE_BYTES);
        if truncated {
            Self::Oversized {
                prefix: text.into(),
            }
        } else if text.is_empty() {
            Self::Empty
        } else {
            Self::Ready { text: text.into() }
        }
    }

    fn preview_source(&self) -> &str {
        match self {
            Self::Empty => "",
            Self::Oversized { prefix } => prefix,
            Self::Ready { text } => text,
        }
    }
}

pub struct SmartPasteProvider {
    ai_config: Arc<RwLock<AiConfig>>,
    last_source: RwLock<Option<(u64, SourceSnapshot)>>,
}

impl SmartPasteProvider {
    pub fn new(ai_config: Arc<RwLock<AiConfig>>) -> Self {
        Self {
            ai_config,
            last_source: RwLock::new(None),
        }
    }

    fn current_ai_config(&self) -> AiConfig {
        self.ai_config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn query_with_clipboard(
        &self,
        ctx: &QueryContext,
        read: impl FnOnce() -> Option<String>,
    ) -> Vec<ResultItem> {
        if !self.supports_mode(&ctx.mode) || ctx.is_cancelled() {
            return Vec::new();
        }
        let from_clipboard = ctx.query.trim().is_empty();
        let snapshot = if !from_clipboard {
            SourceSnapshot::capture(&ctx.query)
        } else if ctx.prefs.clipboard_enabled {
            SourceSnapshot::capture(&read().unwrap_or_default())
        } else {
            SourceSnapshot::Empty
        };
        let items = self.build_catalog(&snapshot, from_clipboard);
        let mut last = self.last_source.write().unwrap_or_else(|e| e.into_inner());
        if ctx.is_cancelled()
            || last
                .as_ref()
                .is_some_and(|(generation, _)| *generation > ctx.generation)
        {
            return Vec::new();
        }
        *last = Some((ctx.generation, snapshot));
        items
    }

    fn build_catalog(&self, snapshot: &SourceSnapshot, from_clipboard: bool) -> Vec<ResultItem> {
        let source = snapshot.preview_source();
        let source_truncated = matches!(snapshot, SourceSnapshot::Oversized { .. });
        let script = detect_script(source);
        let cleaned_url = strip_tracking_params(source);
        let source_line_count = source.lines().count();
        let is_multiline = source_line_count > 1;
        let cleaned_text = clean_plain_text(source);
        let has_messy_ws = source != cleaned_text;
        let is_foreign = script.is_likely_non_english();
        let source_chars = source.chars().count();
        let source_tag = if source.is_empty() {
            "Clipboard is empty — paste or type text above".to_string()
        } else if source_truncated {
            if from_clipboard {
                "From clipboard · input exceeds 256 KiB — analyzing first 256 KiB".to_string()
            } else {
                format!(
                    "{} · input exceeds 256 KiB — analyzing first 256 KiB",
                    script.display_name()
                )
            }
        } else if from_clipboard {
            format!("From clipboard · {source_chars} chars")
        } else {
            format!("{} · {source_chars} chars", script.display_name())
        };
        let source_preview = if source.is_empty() {
            source_tag.clone()
        } else {
            preview_text(source)
        };

        let translate_too_long = source_chars > MAX_TRANSLATE_CHARS;
        let cached_tr = (!source.is_empty() && !translate_too_long)
            .then(|| lookup_cached_translation(source, "en"))
            .flatten();

        let (s_tr_fast, s_tr_ai, s_clean, s_single, s_grammar, s_sum) = if is_foreign {
            (10_000, 9_500, 8_500, 7_500, 8_000, 7_000)
        } else if has_messy_ws || is_multiline {
            (7_500, 7_000, 10_000, 9_500, 9_000, 8_000)
        } else {
            (7_500, 7_000, 9_000, 8_000, 10_000, 8_500)
        };

        let mut items = Vec::new();

        if let Some(clean_u) = cleaned_url {
            let clean_u_chars = clean_u.chars().count();
            let clean_u_preview = preview_text(&clean_u);
            items.push(make_sp_item(
                ITEM_CLEAN_URL,
                "Clean Tracking URL",
                "Strip utm_*, fbclid, gclid, si params",
                "Offline",
                "quicklinks",
                10_500,
                PreviewContent::Rich {
                    title: "Clean Tracking URL".into(),
                    text: clean_u_preview,
                    is_code: false,
                    image_path: None,
                    meta: vec![
                        PreviewMetaRow::new("Detected", "URL with tracking params"),
                        PreviewMetaRow::new("Engine", "Local (0ms)"),
                        PreviewMetaRow::new(
                            "Length",
                            format!("{source_chars} → {clean_u_chars} chars"),
                        ),
                    ],
                },
            ));
        }

        // 1. Fast Translate -> English (Google Translate gtx)
        let tr_preview = if source.is_empty() {
            PreviewContent::Rich {
                title: "Translate → English".into(),
                text: source_tag.clone(),
                is_code: false,
                image_path: None,
                meta: vec![PreviewMetaRow::new("Engine", "Google Translate (Fast)")],
            }
        } else if let Some(hit) = cached_tr {
            let translated_chars = hit.translated.chars().count();
            let translated_preview = hit.translated;
            let detected_lang_name = hit.detected_lang_name;
            PreviewContent::Rich {
                title: "Translate → English".into(),
                text: translated_preview,
                is_code: false,
                image_path: None,
                meta: vec![
                    PreviewMetaRow::new("Detected", detected_lang_name),
                    PreviewMetaRow::new("Engine", "Google Translate (Cached)"),
                    PreviewMetaRow::new(
                        "Length",
                        format!("{source_chars} → {translated_chars} chars"),
                    ),
                ],
            }
        } else {
            PreviewContent::Rich {
                title: "Translate → English".into(),
                // The inspector passes this text directly to the translation worker.
                text: if !from_clipboard && !translate_too_long {
                    source.to_owned()
                } else {
                    source_preview.clone()
                },
                is_code: false,
                image_path: None,
                meta: vec![
                    PreviewMetaRow::new("Detected", script.display_name()),
                    PreviewMetaRow::new("Engine", "Google Translate (Fast)"),
                    PreviewMetaRow::new(
                        "Status",
                        if translate_too_long {
                            format!("Too long for fast translate (max {MAX_TRANSLATE_CHARS} chars)")
                        } else if from_clipboard {
                            "Press Enter to translate".to_string()
                        } else {
                            "Translating…".to_string()
                        },
                    ),
                ],
            }
        };

        items.push(make_sp_item(
            ITEM_TRANSLATE_FAST,
            "Translate → English",
            if source.is_empty() {
                "Auto-detect any language → EN"
            } else {
                &source_tag
            },
            "Fast",
            "clipboard",
            s_tr_fast,
            tr_preview,
        ));

        // 2. AI Natural Translate -> English
        let ai_cfg = self.current_ai_config();
        let ai_engine_label = format!("{} · {}", ai_cfg.backend.as_str(), ai_cfg.model);
        items.push(make_sp_item(
            ITEM_TRANSLATE_AI,
            "Translate (AI Natural)",
            &format!("Natural English phrasing · {ai_engine_label}"),
            "AI",
            "ai",
            s_tr_ai,
            PreviewContent::Rich {
                title: "Translate (AI Natural)".into(),
                text: source_preview.clone(),
                is_code: false,
                image_path: None,
                meta: vec![
                    PreviewMetaRow::new("Detected", script.display_name()),
                    PreviewMetaRow::new("Engine", ai_engine_label.clone()),
                    PreviewMetaRow::new("Action", "Press Enter to translate & paste"),
                ],
            },
        ));

        // 3. Clean Plain Text (Offline)
        let cleaned_chars = cleaned_text.chars().count();
        let cleaned_preview = if source.is_empty() {
            source_tag.clone()
        } else {
            preview_text(&cleaned_text)
        };
        items.push(make_sp_item(
            ITEM_CLEAN_TEXT,
            "Clean Plain Text",
            "Trim, normalize spaces & strip hidden chars",
            "Offline",
            "clipboard",
            s_clean,
            PreviewContent::Rich {
                title: "Clean Plain Text".into(),
                text: cleaned_preview,
                is_code: false,
                image_path: None,
                meta: vec![
                    PreviewMetaRow::new("Detected", script.display_name()),
                    PreviewMetaRow::new("Engine", "Local (0ms)"),
                    PreviewMetaRow::new(
                        "Length",
                        format!("{source_chars} → {cleaned_chars} chars"),
                    ),
                ],
            },
        ));

        // 4. Fix Grammar & Polish (AI)
        items.push(make_sp_item(
            ITEM_FIX_GRAMMAR,
            "Fix Grammar & Polish",
            &format!("Clear, natural English · {ai_engine_label}"),
            "AI",
            "ai",
            s_grammar,
            PreviewContent::Rich {
                title: "Fix Grammar & Polish".into(),
                text: source_preview.clone(),
                is_code: false,
                image_path: None,
                meta: vec![
                    PreviewMetaRow::new("Detected", script.display_name()),
                    PreviewMetaRow::new("Engine", ai_engine_label.clone()),
                    PreviewMetaRow::new("Action", "Press Enter to polish & paste"),
                ],
            },
        ));

        // 5. Join into Single Line (Offline)
        let single_line = join_cleaned_single_line(&cleaned_text);
        let single_line_chars = single_line.chars().count();
        let single_line_preview = if source.is_empty() {
            source_tag.clone()
        } else {
            preview_text(&single_line)
        };
        items.push(make_sp_item(
            ITEM_SINGLE_LINE,
            "Join into Single Line",
            "Collapse line breaks into one clean line",
            "Offline",
            "clipboard",
            s_single,
            PreviewContent::Rich {
                title: "Join into Single Line".into(),
                text: single_line_preview,
                is_code: false,
                image_path: None,
                meta: vec![
                    PreviewMetaRow::new("Lines", format!("{} → 1", source_line_count.max(1))),
                    PreviewMetaRow::new("Engine", "Local (0ms)"),
                    PreviewMetaRow::new(
                        "Length",
                        format!("{source_chars} → {single_line_chars} chars"),
                    ),
                ],
            },
        ));

        // 6. Summarize (AI)
        items.push(make_sp_item(
            ITEM_SUMMARIZE,
            "Summarize",
            &format!("Concise bullet points · {ai_engine_label}"),
            "AI",
            "ai",
            s_sum,
            PreviewContent::Rich {
                title: "Summarize".into(),
                text: source_preview,
                is_code: false,
                image_path: None,
                meta: vec![
                    PreviewMetaRow::new("Detected", script.display_name()),
                    PreviewMetaRow::new("Engine", ai_engine_label),
                    PreviewMetaRow::new("Action", "Press Enter to summarize & paste"),
                ],
            },
        ));

        items
    }
}

impl Provider for SmartPasteProvider {
    fn id(&self) -> &'static str {
        "smart_paste"
    }

    fn prefix(&self) -> Option<&'static str> {
        Some("sp ")
    }

    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::SmartPaste)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        self.query_with_clipboard(ctx, crate::platform::paste::read_clipboard_text)
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        // Direct callers may provide an explicit source before the first query.
        // Once queried, even an empty or oversized snapshot is authoritative.
        let snapshot = self
            .last_source
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, source)| source.clone())
            .unwrap_or_else(|| {
                SourceSnapshot::capture(env.clipboard_text.as_deref().unwrap_or_default())
            });
        let source = match snapshot {
            SourceSnapshot::Empty => {
                return Ok(ExecOutcome::Toast(
                    "Nothing to transform — paste text or copy something first".into(),
                ));
            }
            SourceSnapshot::Oversized { .. } => {
                return Err(anyhow!(
                    "Text exceeds the 256 KiB Smart Paste limit; shorten it or use Clean Plain Text from Clipboard History"
                ));
            }
            SourceSnapshot::Ready { text } => text,
        };

        let transformed = transform(
            item_id,
            &source,
            translate_to_english_cached,
            |prompt, text| run_ai_transform_blocking(&self.current_ai_config(), prompt, text),
        )?;

        if action_id == "copy" {
            return Ok(ExecOutcome::CopyAndToast {
                text: transformed,
                toast: "Copied transformed text".into(),
            });
        }
        Ok(ExecOutcome::PasteText(transformed))
    }
}

fn transform(
    item_id: &str,
    source: &str,
    translate: impl FnOnce(&str) -> Result<TranslationResult>,
    ai: impl FnOnce(&str, &str) -> Result<String>,
) -> Result<String> {
    let prompt = match item_id {
        ITEM_CLEAN_TEXT => return Ok(clean_plain_text(source)),
        ITEM_SINGLE_LINE => return Ok(join_single_line(source)),
        ITEM_CLEAN_URL => {
            return Ok(strip_tracking_params(source).unwrap_or_else(|| source.to_owned()));
        }
        ITEM_TRANSLATE_FAST => {
            // A local validation error must never trigger a second network provider.
            validate_translate_length(source)?;
            return match translate(source) {
                Ok(res) => Ok(res.translated),
                Err(gtx_err) => ai(
                    "Translate the user's text into natural English. Return ONLY the translated text with no explanation or quotes.",
                    source,
                ).map_err(|_| gtx_err),
            };
        }
        ITEM_TRANSLATE_AI => {
            "Translate the user's text into natural, idiomatic English. Preserve meaning and tone. Return ONLY the translated text with no preamble, quotes, or explanation."
        }
        ITEM_FIX_GRAMMAR => {
            "Fix grammar, spelling, and clarity while preserving the author's meaning. Return ONLY the improved text with no preamble or explanation."
        }
        ITEM_SUMMARIZE => {
            "Summarize the user's text into concise bullet points in English. Return ONLY the bullet points with no preamble."
        }
        other => return Err(anyhow!("unknown Smart Paste transform: {other}")),
    };
    ai(prompt, source)
}

fn make_sp_item(
    id: &str,
    title: &str,
    subtitle: &str,
    badge: &str,
    icon_symbol: &str,
    score: i64,
    preview: PreviewContent,
) -> ResultItem {
    ResultItem {
        id: id.to_string(),
        provider_id: "smart_paste",
        title: title.to_string(),
        subtitle: subtitle.to_string(),
        badge: badge.to_string(),
        icon: IconSource::Symbol(icon_symbol.to_string()),
        score,
        preview,
        actions: vec![
            ActionItem::new("paste", "Paste to Active App", "Enter"),
            ActionItem::new("copy", "Copy Transformed Text", "Ctrl+Shift+C"),
        ],
        keywords: vec![
            "smart".into(),
            "paste".into(),
            "translate".into(),
            "sp".into(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::storage::Storage;
    use crate::extensions::ai_chat::AiBackend;
    use std::sync::atomic::AtomicU64;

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
}
