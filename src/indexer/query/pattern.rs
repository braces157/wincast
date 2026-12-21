use super::contains_ascii_ci;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchPattern {
    Substring(String),
    Wildcard(Vec<String>, bool, bool),
}

impl MatchPattern {
    pub fn parse(lower: &str) -> Self {
        if lower.contains('*') || lower.contains('?') {
            let starts_star = lower.starts_with('*');
            let ends_star = lower.ends_with('*');
            let parts: Vec<String> = lower
                .split('*')
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            Self::Wildcard(parts, starts_star, ends_star)
        } else {
            Self::Substring(lower.to_string())
        }
    }

    pub fn matches(&self, haystack: &str) -> bool {
        match self {
            Self::Substring(needle) => haystack.contains(needle.as_str()),
            Self::Wildcard(parts, starts_star, ends_star) => {
                wildcard_match(haystack, parts, *starts_star, *ends_star)
            }
        }
    }

    /// Zero-allocation match for an ASCII haystack against an already-lowercased pattern.
    pub fn matches_ascii_ci(&self, haystack_ascii: &str) -> bool {
        match self {
            Self::Substring(needle) => {
                contains_ascii_ci(haystack_ascii.as_bytes(), needle.as_bytes())
            }
            Self::Wildcard(parts, starts_star, ends_star) => {
                wildcard_match_ascii_ci(haystack_ascii.as_bytes(), parts, *starts_star, *ends_star)
            }
        }
    }

    pub fn as_literal(&self) -> Option<&str> {
        match self {
            Self::Substring(s) => Some(s.as_str()),
            Self::Wildcard(..) => None,
        }
    }
}

fn wildcard_match(text: &str, parts: &[String], starts_star: bool, ends_star: bool) -> bool {
    if parts.is_empty() {
        return true;
    }
    let mut rest = text;
    for (idx, part) in parts.iter().enumerate() {
        let first = idx == 0;
        let last = idx + 1 == parts.len();
        if first && !starts_star {
            let Some(after) = strip_qmark_prefix(rest, part) else {
                return false;
            };
            rest = after;
        } else if last && !ends_star {
            return ends_with_qmark(rest, part);
        } else {
            let Some(after) = find_qmark_substring(rest, part) else {
                return false;
            };
            rest = after;
        }
    }
    if !ends_star && parts.len() == 1 && !starts_star {
        return rest.is_empty();
    }
    true
}

fn strip_qmark_prefix<'a>(text: &'a str, pat: &str) -> Option<&'a str> {
    let mut t_chars = text.char_indices();
    for pc in pat.chars() {
        let (_, tc) = t_chars.next()?;
        if pc != '?' && pc != tc {
            return None;
        }
    }
    let next_idx = t_chars.next().map(|(i, _)| i).unwrap_or(text.len());
    Some(&text[next_idx..])
}

fn ends_with_qmark(text: &str, pat: &str) -> bool {
    let t_count = text.chars().count();
    let p_count = pat.chars().count();
    if p_count > t_count {
        return false;
    }
    text.chars()
        .skip(t_count - p_count)
        .zip(pat.chars())
        .all(|(tc, pc)| pc == '?' || pc == tc)
}

fn find_qmark_substring<'a>(text: &'a str, pat: &str) -> Option<&'a str> {
    if !pat.contains('?') {
        return text.find(pat).map(|i| &text[i + pat.len()..]);
    }
    for (byte_idx, _) in text.char_indices() {
        if let Some(after) = strip_qmark_prefix(&text[byte_idx..], pat) {
            return Some(after);
        }
    }
    None
}

fn wildcard_match_ascii_ci(
    text: &[u8],
    parts: &[String],
    starts_star: bool,
    ends_star: bool,
) -> bool {
    if parts.is_empty() {
        return true;
    }
    let mut rest = text;
    for (idx, part) in parts.iter().enumerate() {
        let pat = part.as_bytes();
        let first = idx == 0;
        let last = idx + 1 == parts.len();
        if first && !starts_star {
            if pat.len() > rest.len()
                || !rest[..pat.len()]
                    .iter()
                    .zip(pat.iter())
                    .all(|(&t, &p)| p == b'?' || t.to_ascii_lowercase() == p)
            {
                return false;
            }
            rest = &rest[pat.len()..];
        } else if last && !ends_star {
            if pat.len() > rest.len() {
                return false;
            }
            let tail = &rest[rest.len() - pat.len()..];
            return tail
                .iter()
                .zip(pat.iter())
                .all(|(&t, &p)| p == b'?' || t.to_ascii_lowercase() == p);
        } else {
            let mut found = None;
            if pat.len() <= rest.len() {
                for start in 0..=(rest.len() - pat.len()) {
                    if rest[start..start + pat.len()]
                        .iter()
                        .zip(pat.iter())
                        .all(|(&t, &p)| p == b'?' || t.to_ascii_lowercase() == p)
                    {
                        found = Some(&rest[start + pat.len()..]);
                        break;
                    }
                }
            }
            let Some(after) = found else {
                return false;
            };
            rest = after;
        }
    }
    if !ends_star && parts.len() == 1 && !starts_star {
        return rest.is_empty();
    }
    true
}
