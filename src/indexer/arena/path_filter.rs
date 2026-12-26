use super::{FileArena, NO_PARENT};
use crate::indexer::query::ParsedQuery;
use memchr::memmem::Finder;

/// Checks the words of a query that look at the whole path, such as `src\main` or `path:docs`.
pub(super) struct PathTest<'q> {
    parsed: &'q ParsedQuery,
    texts: Vec<PathText<'q>>,
    /// Wildcards are compared with the whole path, but only if it contains their plain parts.
    has_wildcards: bool,
}

/// Text that a path must or must not contain.
struct PathText<'q> {
    text: &'q str,
    /// The text split at its last backslash: what the folder must end with, and the name start with.
    split: Option<(&'q str, &'q str)>,
    negated: bool,
    /// Names that contain the text, or that start as they must.
    names: Bits,
    /// Folders with the text in their path, so that everything inside them has it too.
    folders: Bits,
}

impl<'q> PathTest<'q> {
    pub(super) fn new(parsed: &'q ParsedQuery, arena: &FileArena) -> Self {
        let mut wanted = Vec::new();
        let mut has_wildcards = false;
        for term in parsed.terms.iter().filter(|term| term.match_path) {
            has_wildcards |= term.pattern.as_literal().is_none();
            if term.pattern.as_literal().is_some() || !term.negated {
                let parts = term.pattern.literal_parts().filter(|part| !part.is_empty());
                wanted.extend(parts.map(|part| (part, term.negated)));
            }
        }
        let folders = arena.folders_from_the_top();
        let texts = wanted
            .into_iter()
            .map(|(text, negated)| PathText::new(text, negated, arena, &folders));
        Self {
            parsed,
            texts: texts.collect(),
            has_wildcards,
        }
    }

    #[inline]
    pub(super) fn accepts(&self, arena: &FileArena, idx: u32) -> bool {
        self.texts
            .iter()
            .all(|text| text.is_in_path(arena, idx) != text.negated)
            && (!self.has_wildcards || self.parsed.matches_path(&arena.lower_path(idx)))
    }
}

impl<'q> PathText<'q> {
    fn new(text: &'q str, negated: bool, arena: &FileArena, folders: &[u32]) -> Self {
        let mut this = Self {
            text,
            split: text.rsplit_once('\\'),
            negated,
            names: Bits::new(arena.names.len()),
            folders: Bits::new(arena.nodes.len()),
        };
        let all_names = 0..arena.names.len() as u32;
        let names = &mut this.names;
        match this.split {
            Some((_, start)) => {
                let sorted = arena.sorted_names();
                let loose = (sorted..all_names.end)
                    .filter(|&name| arena.names.lower(name).starts_with(start));
                let sorted = arena.names.starting_with(sorted, start);
                sorted.chain(loose).for_each(|name| names.set(name));
            }
            None => {
                let text = Finder::new(text);
                let visit = |name| names.set(name);
                arena.names.containing(all_names, &text, visit);
            }
        }
        // Everything in a folder that ends the right way has text that stops at the backslash.
        let whole_folder = this.split.filter(|(_, start)| start.is_empty());
        for &folder in folders {
            let ends = |(end, _): (&str, &str)| arena.path_ends_with(folder, end);
            if this.is_in_path(arena, folder) || whole_folder.is_some_and(ends) {
                this.folders.set(folder);
            }
        }
        this
    }

    /// For folders, the ones above must have been looked at.
    #[inline]
    fn is_in_path(&self, arena: &FileArena, idx: u32) -> bool {
        let node = arena.nodes[idx as usize];
        if self.folders.has(node.parent) {
            return true;
        }
        if node.parent == NO_PARENT {
            return arena.names.lower(node.name()).contains(self.text);
        }
        self.names.has(node.name())
            && self.split.is_none_or(|(end, start)| {
                !start.is_empty() && arena.path_ends_with(node.parent, end)
            })
    }
}

impl FileArena {
    /// All folders, each after the one it is in.
    fn folders_from_the_top(&self) -> Vec<u32> {
        let mut levels: Vec<Vec<u32>> = Vec::new();
        for (idx, node) in (0..).zip(&*self.nodes) {
            if !node.is_dir() || !node.is_alive() {
                continue;
            }
            let level = match node.depth() {
                // Nodes do not count any further.
                31 => self.chain(idx).count(),
                depth => depth.into(),
            };
            if levels.len() <= level {
                levels.resize_with(level + 1, Vec::new);
            }
            levels[level].push(idx);
        }
        levels.concat()
    }

    /// Whether the path of a folder ends with this text, without the backslash that follows.
    fn path_ends_with(&self, idx: u32, end: &str) -> bool {
        let node = self.nodes[idx as usize];
        let name = self.names.lower(node.name()).trim_end_matches('\\');
        // The name of a root is a whole path.
        match end.rsplit_once('\\').filter(|_| node.parent != NO_PARENT) {
            Some((above, last)) => name == last && self.path_ends_with(node.parent, above),
            None => name.ends_with(end),
        }
    }
}

struct Bits(Vec<u64>);

impl Bits {
    fn new(count: usize) -> Self {
        Self(vec![0; count.div_ceil(64)])
    }

    #[inline]
    fn set(&mut self, at: u32) {
        self.0[at as usize / 64] |= 1 << (at % 64);
    }

    #[inline]
    fn has(&self, at: u32) -> bool {
        let word = self.0.get(at as usize / 64);
        word.is_some_and(|word| word >> (at % 64) & 1 == 1)
    }
}
