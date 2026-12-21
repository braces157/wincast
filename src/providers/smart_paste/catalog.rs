use super::transforms::join_cleaned_single_line;
use super::translate::MAX_TRANSLATE_CHARS;
use super::{
    ITEM_CLEAN_TEXT, ITEM_CLEAN_URL, ITEM_FIX_GRAMMAR, ITEM_SINGLE_LINE, ITEM_SUMMARIZE,
    ITEM_TRANSLATE_AI, ITEM_TRANSLATE_FAST, SmartPasteProvider, SourceSnapshot, clean_plain_text,
    detect_script, lookup_cached_translation, strip_tracking_params,
};
use crate::core::types::{ActionItem, IconSource, PreviewContent, PreviewMetaRow, ResultItem};

const PREVIEW_TEXT_CHARS: usize = 2048;

fn preview_text(text: &str) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(PREVIEW_TEXT_CHARS).collect();
    if chars.next().is_some() && out.pop().is_some() {
        out.push('…');
    }
    out
}

impl SmartPasteProvider {
    pub(super) fn build_catalog(
        &self,
        snapshot: &SourceSnapshot,
        from_clipboard: bool,
    ) -> Vec<ResultItem> {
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
