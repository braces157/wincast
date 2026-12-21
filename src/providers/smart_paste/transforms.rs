use super::translate::validate_translate_length;
use super::{
    ITEM_CLEAN_TEXT, ITEM_CLEAN_URL, ITEM_FIX_GRAMMAR, ITEM_SINGLE_LINE, ITEM_SUMMARIZE,
    ITEM_TRANSLATE_AI, ITEM_TRANSLATE_FAST, TranslationResult,
};
use anyhow::{Result, anyhow};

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

pub(super) fn join_cleaned_single_line(cleaned: &str) -> String {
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

pub(super) fn transform(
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
