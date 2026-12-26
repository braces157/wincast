use super::{KindFilter, ParsedQuery};

const BASE: i64 = 10_000;
const EXACT: i64 = 30_000;
const STARTS: i64 = 18_000;
const WORD_STARTS: i64 = 9_000;
const CONTAINS: i64 = 3_000;
const WILDCARD: i64 = 4_000;
const FOLDER: i64 = 400;

impl ParsedQuery {
    pub(crate) const MAX_PLACE_SCORE: i64 = FOLDER;
    /// The best score of a name that does not start with `leading_word`.
    pub(crate) const MAX_SCORE_ELSEWHERE: i64 = BASE + WORD_STARTS + FOLDER;

    /// The one word that decides the score. Every name that starts with it scores above
    /// `MAX_SCORE_ELSEWHERE`, wherever it is.
    pub(crate) fn leading_word(&self) -> Option<&str> {
        let mut scored = self.scored_terms();
        let word = scored.next()?.pattern.as_literal()?;
        (scored.next().is_none() && !word.is_empty()).then_some(word)
    }

    pub(crate) fn name_score_lower(&self, lower_name: &str) -> i64 {
        let is_stem = |word: &str| {
            let rest = lower_name.strip_prefix(word);
            rest.is_some_and(|rest| rest.is_empty() || rest.rfind('.') == Some(0))
        };
        let fit = |word: &str| {
            if is_stem(word) {
                EXACT
            } else if lower_name.starts_with(word) {
                STARTS
            } else if is_word_boundary_match(lower_name, word) {
                WORD_STARTS
            } else {
                CONTAINS
            }
        };
        let words = self
            .scored_terms()
            .map(|term| term.pattern.as_literal().map_or(WILDCARD, fit));
        BASE + words.sum::<i64>() - (lower_name.len().min(120) as i64) * 8
    }

    /// What an entry's place adds. Folders come first, and shallow entries before deep ones.
    pub(crate) fn place_score(&self, is_dir: bool, depth: u8) -> i64 {
        let folder = if is_dir && self.kind == KindFilter::Any {
            FOLDER
        } else {
            0
        };
        folder - i64::from(depth) * 120
    }

    fn scored_terms(&self) -> impl Iterator<Item = &super::QueryTerm> {
        self.terms
            .iter()
            .filter(|term| !term.negated && !term.match_path)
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
