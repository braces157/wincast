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
            if let Some(rest) = lower
                .strip_prefix("folder:")
                .or_else(|| lower.strip_prefix("dir:"))
            {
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

    #[inline]
    pub fn matches_kind_and_ext(
        &self,
        ext_hash: u16,
        is_dir: bool,
        raw_name: &str,
        is_ascii: bool,
    ) -> bool {
        match self.kind {
            KindFilter::Any => {}
            KindFilter::FilesOnly if is_dir => return false,
            KindFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }
        if self.extensions.is_empty() {
            return true;
        }
        if is_dir || ext_hash == 0 {
            return false;
        }
        if !self.extensions.iter().any(|(h, _)| *h == ext_hash) {
            return false;
        }
        let raw_ext = extract_ext_lower(raw_name);
        if is_ascii {
            self.extensions
                .iter()
                .any(|(_, e)| raw_ext.eq_ignore_ascii_case(e))
        } else {
            let lower = raw_ext.to_lowercase();
            self.extensions.iter().any(|(_, e)| e.as_str() == lower)
        }
    }

    pub fn matches_name_raw(
        &self,
        raw_name: &str,
        is_ascii: bool,
        ext_hash: u16,
        is_dir: bool,
        scratch: &mut String,
    ) -> bool {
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
            if !self.extensions.iter().any(|(h, _)| *h == ext_hash) {
                return false;
            }
        }

        if is_ascii {
            if !self.extensions.is_empty() {
                let raw_ext = extract_ext_lower(raw_name);
                if !self
                    .extensions
                    .iter()
                    .any(|(_, e)| raw_ext.eq_ignore_ascii_case(e))
                {
                    return false;
                }
            }
            for term in &self.terms {
                if term.match_path {
                    continue;
                }
                let hit = term.pattern.matches_ascii_ci(raw_name);
                if term.negated {
                    if hit {
                        return false;
                    }
                } else if !hit {
                    return false;
                }
            }
            return true;
        }

        scratch.clear();
        for ch in raw_name.chars() {
            for lc in ch.to_lowercase() {
                scratch.push(lc);
            }
        }
        self.matches_name_fast(scratch.as_str(), ext_hash, is_dir)
    }

    pub fn score_candidate_raw(
        &self,
        raw_name: &str,
        is_ascii: bool,
        is_dir: bool,
        depth: u8,
        scratch: &mut String,
    ) -> i64 {
        if is_ascii {
            scratch.clear();
            scratch.reserve(raw_name.len());
            for &b in raw_name.as_bytes() {
                scratch.push(b.to_ascii_lowercase() as char);
            }
            return self.score_candidate(scratch.as_str(), is_dir, depth);
        }
        // For non-ASCII, `matches_name_raw` already populated `scratch`, or we fill it here.
        if scratch.is_empty() && !raw_name.is_empty() {
            for ch in raw_name.chars() {
                for lc in ch.to_lowercase() {
                    scratch.push(lc);
                }
            }
        }
        self.score_candidate(scratch.as_str(), is_dir, depth)
    }

    /// Zero-copy scoring for ASCII names: matches and scores directly on bytes
    /// without allocating or lowercasing into a scratch buffer.
    pub fn score_candidate_ascii_ci(&self, raw_ascii: &str, is_dir: bool, depth: u8) -> i64 {
        let bytes = raw_ascii.as_bytes();
        let mut score: i64 = 10_000;
        let stem = match bytes.iter().rposition(|&b| b == b'.') {
            Some(dot) => &bytes[..dot],
            None => bytes,
        };

        for term in &self.terms {
            if term.negated || term.match_path {
                continue;
            }
            if let Some(lit) = term.pattern.as_literal() {
                let lit_bytes = lit.as_bytes();
                if eq_ascii_ci(bytes, lit_bytes) || eq_ascii_ci(stem, lit_bytes) {
                    score += 30_000;
                } else if starts_with_ascii_ci(bytes, lit_bytes) {
                    score += 18_000;
                } else if is_word_boundary_match_ascii_ci(bytes, lit_bytes) {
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
        score -= (bytes.len().min(120) as i64) * 8;
        score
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
            if !self
                .extensions
                .iter()
                .any(|(_, e)| e.as_str() == actual_ext)
            {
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
        let name_stem = lower_name
            .rsplit_once('.')
            .map(|(s, _)| s)
            .unwrap_or(lower_name);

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

#[inline]
fn fold_ext_hash(h: u32) -> u16 {
    let folded = (((h >> 16) ^ (h & 0xFFFF)) & 0x0FFF) as u16;
    if folded == 0 { 1 } else { folded }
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
    fold_ext_hash(h)
}

pub fn hash_ext_raw(raw_name: &str) -> u16 {
    let ext = extract_ext_lower(raw_name);
    if ext.is_empty() {
        return 0;
    }
    if ext.is_ascii() {
        let mut h: u32 = 2166136261;
        for &b in ext.as_bytes() {
            h ^= u32::from(b.to_ascii_lowercase());
            h = h.wrapping_mul(16777619);
        }
        fold_ext_hash(h)
    } else {
        hash_ext(&ext.to_lowercase())
    }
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

#[inline]
pub(crate) fn eq_ascii_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x.eq_ignore_ascii_case(&y))
}

#[inline]
pub(crate) fn starts_with_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len()
        && haystack[..needle.len()]
            .iter()
            .zip(needle)
            .all(|(&h, &n)| h.eq_ignore_ascii_case(&n))
}

#[inline]
fn find_byte_pair(haystack: &[u8], lo: u8, hi: u8) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let lo_mask = u64::from_le_bytes([lo; 8]);
    let hi_mask = u64::from_le_bytes([hi; 8]);
    let mut i = 0usize;
    while i + 8 <= haystack.len() {
        let chunk = u64::from_le_bytes([
            haystack[i],
            haystack[i + 1],
            haystack[i + 2],
            haystack[i + 3],
            haystack[i + 4],
            haystack[i + 5],
            haystack[i + 6],
            haystack[i + 7],
        ]);
        let xlo = chunk ^ lo_mask;
        let xhi = chunk ^ hi_mask;
        let m = (xlo.wrapping_sub(ONES) & !xlo & HIGHS) | (xhi.wrapping_sub(ONES) & !xhi & HIGHS);
        if m != 0 {
            let rel = (m.trailing_zeros() as usize) >> 3;
            if rel < 8 {
                let b = haystack[i + rel];
                if b == lo || b == hi {
                    return Some(i + rel);
                }
            }
            for k in 0..8 {
                let b = haystack[i + k];
                if b == lo || b == hi {
                    return Some(i + k);
                }
            }
        }
        i += 8;
    }
    while i < haystack.len() {
        let b = haystack[i];
        if b == lo || b == hi {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
pub(crate) fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let nlen = needle.len();
    if nlen > haystack.len() {
        return None;
    }
    let first_lower = needle[0].to_ascii_lowercase();
    let first_upper = first_lower.to_ascii_uppercase();
    let max_start = haystack.len() - nlen;
    let mut i = 0usize;
    while i <= max_start {
        let rel = find_byte_pair(&haystack[i..=max_start], first_lower, first_upper)?;
        let pos = i + rel;
        if nlen == 1 {
            return Some(pos);
        }
        let mut j = 1usize;
        while j < nlen {
            if !haystack[pos + j].eq_ignore_ascii_case(&needle[j]) {
                break;
            }
            j += 1;
        }
        if j == nlen {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

#[inline]
pub(crate) fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    find_ascii_ci(haystack, needle_lower).is_some()
}

pub(crate) fn is_word_boundary_match_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    let mut start = 0usize;
    while start <= haystack.len() - needle.len() {
        let Some(rel) = find_ascii_ci(&haystack[start..], needle) else {
            return false;
        };
        let abs = start + rel;
        if abs == 0 {
            return true;
        }
        if !haystack[abs - 1].is_ascii_alphanumeric() {
            return true;
        }
        start = abs + needle.len();
    }
    false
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
}
