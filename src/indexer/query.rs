#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    Any,
    FilesOnly,
    FoldersOnly,
}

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

    pub fn as_literal(&self) -> Option<&str> {
        match self {
            Self::Substring(s) => Some(s.as_str()),
            Self::Wildcard(..) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerm {
    pub pattern: MatchPattern,
    pub negated: bool,
    pub match_path: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub raw: String,
    pub kind: KindFilter,
    pub extensions: Vec<(u16, String)>,
    pub terms: Vec<QueryTerm>,
    pub needs_path: bool,
}

impl ParsedQuery {
    pub fn parse(input: &str) -> Self {
        let mut kind = KindFilter::Any;
        let mut extensions = Vec::new();
        let mut terms = Vec::new();
        let mut needs_path = false;

        for raw_tok in split_query_tokens(input) {
            if raw_tok.is_empty() {
                continue;
            }
            let (negated, body) = match raw_tok.strip_prefix('!') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, raw_tok.as_str()),
            };
            let lower = body.to_lowercase();

            if !negated && matches!(lower.as_str(), "folder:" | "dir:" | "folders:") {
                kind = KindFilter::FoldersOnly;
                continue;
            }
            if !negated && matches!(lower.as_str(), "file:" | "files:") {
                kind = KindFilter::FilesOnly;
                continue;
            }
            if !negated && let Some(ext_arg) = lower.strip_prefix("ext:") {
                for piece in ext_arg.split([';', ',']) {
                    let clean = piece.trim().trim_start_matches('.');
                    if !clean.is_empty() {
                        extensions.push((hash_ext(clean), clean.to_string()));
                    }
                }
                continue;
            }
            if let Some(rest) = lower.strip_prefix("folder:").or_else(|| lower.strip_prefix("dir:")) {
                if !negated {
                    kind = KindFilter::FoldersOnly;
                }
                if !rest.is_empty() {
                    let norm = normalize_slashes(rest);
                    let match_path = norm.contains('\\');
                    needs_path |= match_path;
                    terms.push(QueryTerm {
                        pattern: MatchPattern::parse(&norm),
                        negated,
                        match_path,
                    });
                }
                continue;
            }
            if let Some(rest) = lower.strip_prefix("file:") {
                if !negated {
                    kind = KindFilter::FilesOnly;
                }
                if !rest.is_empty() {
                    let norm = normalize_slashes(rest);
                    let match_path = norm.contains('\\');
                    needs_path |= match_path;
                    terms.push(QueryTerm {
                        pattern: MatchPattern::parse(&norm),
                        negated,
                        match_path,
                    });
                }
                continue;
            }
            if let Some(rest) = lower.strip_prefix("path:") {
                if !rest.is_empty() {
                    let norm = normalize_slashes(rest);
                    needs_path = true;
                    terms.push(QueryTerm {
                        pattern: MatchPattern::parse(&norm),
                        negated,
                        match_path: true,
                    });
                }
                continue;
            }

            let norm = normalize_slashes(&lower);
            let match_path = norm.contains('\\') || norm.contains(':');
            needs_path |= match_path;
            terms.push(QueryTerm {
                pattern: MatchPattern::parse(&norm),
                negated,
                match_path,
            });
        }

        Self {
            raw: input.trim().to_string(),
            kind,
            extensions,
            terms,
            needs_path,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.extensions.is_empty() && self.kind == KindFilter::Any
    }

    pub fn has_positive_name_terms(&self) -> bool {
        self.terms.iter().any(|t| !t.negated && !t.match_path)
    }

    pub fn matches_name_fast(&self, lower_name: &str, ext_hash: u16, is_dir: bool) -> bool {
        match self.kind {
            KindFilter::Any => {}
            KindFilter::FilesOnly if is_dir => return false,
            KindFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }

        if !self.extensions.is_empty() {
            if is_dir || ext_hash == 0 {
                return false;
            }
            let hash_hit = self.extensions.iter().any(|(h, _)| *h == ext_hash);
            if !hash_hit {
                return false;
            }
            let actual_ext = extract_ext_lower(lower_name);
            if !self.extensions.iter().any(|(_, e)| e.as_str() == actual_ext) {
                return false;
            }
        }

        for term in &self.terms {
            if term.match_path {
                continue;
            }
            let hit = term.pattern.matches(lower_name);
            if term.negated {
                if hit {
                    return false;
                }
            } else if !hit {
                return false;
            }
        }
        true
    }

    pub fn matches_path(&self, lower_path: &str) -> bool {
        for term in &self.terms {
            if !term.match_path {
                continue;
            }
            let hit = term.pattern.matches(lower_path);
            if term.negated {
                if hit {
                    return false;
                }
            } else if !hit {
                return false;
            }
        }
        true
    }

    pub fn score_candidate(&self, lower_name: &str, is_dir: bool, depth: u8) -> i64 {
        let mut score: i64 = 10_000;
        let name_stem = lower_name.rsplit_once('.').map(|(s, _)| s).unwrap_or(lower_name);

        for term in &self.terms {
            if term.negated || term.match_path {
                continue;
            }
            if let Some(lit) = term.pattern.as_literal() {
                if lower_name == lit || name_stem == lit {
                    score += 30_000;
                } else if lower_name.starts_with(lit) {
                    score += 18_000;
                } else if is_word_boundary_match(lower_name, lit) {
                    score += 9_000;
                } else {
                    score += 3_000;
                }
            } else {
                score += 4_000;
            }
        }

        if is_dir && self.kind == KindFilter::Any {
            score += 400;
        }
        score -= i64::from(depth) * 120;
        score -= (lower_name.len().min(120) as i64) * 8;
        score
    }
}

pub fn hash_ext(ext_lower: &str) -> u16 {
    if ext_lower.is_empty() {
        return 0;
    }
    let mut h: u32 = 2166136261;
    for b in ext_lower.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    let folded = ((h >> 16) ^ (h & 0xFFFF)) as u16;
    if folded == 0 { 1 } else { folded }
}

pub fn extract_ext_lower(lower_name: &str) -> &str {
    match lower_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 => ext,
        _ => "",
    }
}

fn normalize_slashes(s: &str) -> String {
    s.replace('/', "\\")
}

fn split_query_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_word_boundary_match(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        if abs == 0 {
            return true;
        }
        if let Some(prev) = haystack[..abs].chars().next_back()
            && !prev.is_alphanumeric()
        {
            return true;
        }
        start = abs + needle.len();
    }
    false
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

#[cfg(test)]
mod tests {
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
}
