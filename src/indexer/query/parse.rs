use super::{KindFilter, MatchPattern, ParsedQuery, QueryTerm};

/// Nobody types this much, but any program can ask the service. The rest is left out, so that a
/// single search cannot keep it busy for long.
const MAX_BYTES: usize = 4_096;
const MAX_WORDS: usize = 64;

impl ParsedQuery {
    pub fn parse(input: &str) -> Self {
        let input = &input[..input.floor_char_boundary(MAX_BYTES)];
        let mut kind = KindFilter::Any;
        let mut extensions = Vec::new();
        let mut terms = Vec::new();
        let mut needs_path = false;

        for raw_tok in split_query_tokens(input).into_iter().take(MAX_WORDS) {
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
                        extensions.push(clean.to_string());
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

    /// The plain words, to look for names that nearly contain them.
    pub(crate) fn fuzzy_text(&self) -> String {
        let words: Vec<&str> = self
            .terms
            .iter()
            .filter(|term| !term.negated && !term.match_path)
            .filter_map(|term| term.pattern.as_literal())
            .collect();
        words.join(" ")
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
