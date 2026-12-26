use super::{KindFilter, ParsedQuery};

impl ParsedQuery {
    pub(crate) fn accepts_kind(&self, is_dir: bool) -> bool {
        match self.kind {
            KindFilter::FoldersOnly if !is_dir => false,
            KindFilter::FilesOnly if is_dir => false,
            // Only files have an extension.
            _ => !is_dir || self.extensions.is_empty(),
        }
    }

    /// Whether a lowercase name fits every word and extension that does not look at the path.
    pub(crate) fn matches_lower(&self, lower_name: &str) -> bool {
        self.accepts_extension(lower_name)
            && self
                .name_terms()
                .all(|term| term.pattern.matches(lower_name) != term.negated)
    }

    /// Whether a name may be guessed at when its plain words match nothing.
    pub(crate) fn accepts_fuzzy(&self, lower_name: &str) -> bool {
        self.accepts_extension(lower_name)
            && self
                .name_terms()
                .filter(|term| term.negated || term.pattern.as_literal().is_none())
                .all(|term| term.pattern.matches(lower_name) != term.negated)
    }

    /// The longest text that every matching name contains. Looking for it in all names at once
    /// is much quicker than testing them one by one.
    pub(crate) fn needle(&self) -> Option<String> {
        let extension = match self.extensions.as_slice() {
            [only] => format!(".{only}"),
            _ => String::new(),
        };
        self.name_terms()
            .filter(|term| !term.negated)
            .flat_map(|term| term.pattern.literal_parts())
            .chain([extension.as_str()])
            .max_by_key(|text| text.len())
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    }

    pub fn matches_path(&self, lower_path: &str) -> bool {
        self.terms
            .iter()
            .filter(|term| term.match_path)
            .all(|term| term.pattern.matches(lower_path) != term.negated)
    }

    fn name_terms(&self) -> impl Iterator<Item = &super::QueryTerm> {
        self.terms.iter().filter(|term| !term.match_path)
    }

    fn accepts_extension(&self, lower_name: &str) -> bool {
        if self.extensions.is_empty() {
            return true;
        }
        let extension = file_extension(lower_name);
        !extension.is_empty() && self.extensions.iter().any(|wanted| wanted == extension)
    }
}

fn file_extension(name: &str) -> &str {
    match memchr::memrchr(b'.', name.as_bytes()) {
        Some(dot) if dot > 0 && name.len() - dot <= 17 => &name[dot + 1..],
        _ => "",
    }
}
