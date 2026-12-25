mod matching;
mod parse;
mod pattern;
mod score;
#[cfg(test)]
mod tests;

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
    pub extensions: Vec<String>,
    pub terms: Vec<QueryTerm>,
    pub needs_path: bool,
}
