use super::{
    KindFilter, ParsedQuery, eq_ascii_ci, is_word_boundary_match_ascii_ci, starts_with_ascii_ci,
};

impl ParsedQuery {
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
