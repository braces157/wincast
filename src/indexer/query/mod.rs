mod ascii;
mod matching;
mod parse;
mod pattern;
mod score;
#[cfg(test)]
mod tests;

pub(crate) use ascii::{
    eq_ascii_ci, find_ascii_ci, is_word_boundary_match_ascii_ci, starts_with_ascii_ci,
};
pub use matching::{extract_ext_lower, hash_ext, hash_ext_raw};
pub use pattern::MatchPattern;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    Any,
    FilesOnly,
    FoldersOnly,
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

#[inline]
pub(crate) fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    find_ascii_ci(haystack, needle_lower).is_some()
}
