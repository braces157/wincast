use super::names::letters_in;
use super::{FileArena, FileHit, path_filter::PathTest};
use crate::indexer::query::ParsedQuery;
use memchr::memmem::Finder;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

/// How much is read before asking whether the search was cancelled.
const BLOCK: u32 = 16_384;

/// The best matches so far. Equal scores are ordered by node, so results never flicker.
#[derive(Clone)]
struct Best {
    limit: usize,
    heap: BinaryHeap<Reverse<(i64, Reverse<u32>)>>,
}

impl Best {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            heap: BinaryHeap::with_capacity(limit.min(256)),
        }
    }

    /// A lower score cannot get in any more.
    #[inline]
    fn floor(&self) -> i64 {
        match self.heap.peek() {
            Some(Reverse((score, _))) if self.heap.len() == self.limit => *score,
            _ => i64::MIN,
        }
    }

    #[inline]
    fn add(&mut self, score: i64, idx: u32) {
        let entry = Reverse((score, Reverse(idx)));
        if self.heap.len() < self.limit {
            self.heap.push(entry);
        } else if let Some(mut worst) = self.heap.peek_mut()
            && entry < *worst
        {
            *worst = entry;
        }
    }

    fn into_sorted(self) -> Vec<(i64, u32)> {
        // `Reverse` sorts the best first.
        let ranked = self.heap.into_sorted_vec();
        ranked
            .into_iter()
            .map(|Reverse((score, Reverse(idx)))| (score, idx))
            .collect()
    }
}

/// A quick way to skip most names, before a `NameTest` looks at the rest.
#[derive(Clone, Copy)]
enum Filter<'q> {
    Nothing,
    /// Text that must be in the name.
    Text(&'q Finder<'q>),
    /// Letters that must be in the name, as in `letters_in`.
    Letters(u32),
}

/// Scores one name. The entries that carry it are looked at only when this returns a score.
trait NameTest {
    fn score(&mut self, arena: &FileArena, name: u32) -> Option<i64>;
    /// What the entry itself adds, or `None` when it is not wanted.
    fn place(&mut self, arena: &FileArena, idx: u32) -> Option<i64>;
    /// The most `place` can add.
    const MAX_PLACE: i64;
}

struct WordTest<'s> {
    parsed: &'s ParsedQuery,
    paths: Option<&'s PathTest<'s>>,
}

impl NameTest for WordTest<'_> {
    const MAX_PLACE: i64 = ParsedQuery::MAX_PLACE_SCORE;

    #[inline]
    fn score(&mut self, arena: &FileArena, name: u32) -> Option<i64> {
        let name = arena.names.lower(name);
        self.parsed
            .matches_lower(name)
            .then(|| self.parsed.name_score_lower(name))
    }

    #[inline]
    fn place(&mut self, arena: &FileArena, idx: u32) -> Option<i64> {
        let node = arena.nodes[idx as usize];
        if !node.is_alive() || !self.parsed.accepts_kind(node.is_dir()) {
            return None;
        }
        if self.paths.is_some_and(|paths| !paths.accepts(arena, idx)) {
            return None;
        }
        Some(self.parsed.place_score(node.is_dir(), node.depth()))
    }
}

struct FuzzyTest<'s> {
    parsed: &'s ParsedQuery,
    pattern: &'s Pattern,
    /// Words whose letters must all appear in order. Rejects most names cheaply.
    letters: Option<&'s [&'s str]>,
    matcher: Matcher,
    utf32: Vec<char>,
}

impl NameTest for FuzzyTest<'_> {
    const MAX_PLACE: i64 = 0;

    #[inline]
    fn score(&mut self, arena: &FileArena, name: u32) -> Option<i64> {
        let name = arena.names.lower(name);
        let has_letters = self.letters.is_none_or(|words| {
            words
                .iter()
                .all(|word| has_letters_in_order(name.as_bytes(), word.as_bytes()))
        });
        // An `e` also fits an `é`.
        if (!has_letters && name.is_ascii()) || !self.parsed.accepts_fuzzy(name) {
            return None;
        }
        let haystack = Utf32Str::new(name, &mut self.utf32);
        let score = self.pattern.score(haystack, &mut self.matcher)?;
        Some(i64::from(score) * 10)
    }

    #[inline]
    fn place(&mut self, arena: &FileArena, idx: u32) -> Option<i64> {
        let node = arena.nodes[idx as usize];
        let is_wanted = node.is_alive() && self.parsed.accepts_kind(node.is_dir());
        is_wanted.then(|| i64::from(node.depth()) * -100)
    }
}

impl FileArena {
    pub fn search<F>(&self, raw_query: &str, limit: usize, is_cancelled: F) -> Vec<FileHit>
    where
        F: Fn() -> bool,
    {
        let parsed = ParsedQuery::parse(raw_query);
        let is_ready = self.loading.is_none() && !self.nodes.is_empty();
        if parsed.is_empty() || limit == 0 || !is_ready || is_cancelled() {
            return Vec::new();
        }
        let ranked = self.rank(&parsed, limit, &is_cancelled).unwrap_or_default();
        ranked
            .into_iter()
            .take(limit)
            .filter_map(|(score, idx)| {
                let node = self.nodes[idx as usize];
                let path = self.reconstruct_path(idx);
                (!path.is_empty()).then(|| FileHit {
                    name: self.names.real(node.name()),
                    path,
                    is_dir: node.is_dir(),
                    score,
                })
            })
            .collect()
    }

    /// The best matches in order, or `None` when cancelled.
    fn rank(
        &self,
        parsed: &ParsedQuery,
        limit: usize,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Option<Vec<(i64, u32)>> {
        let paths = parsed.needs_path.then(|| PathTest::new(parsed, self));
        let words = || WordTest {
            parsed,
            paths: paths.as_ref(),
        };
        let needle = parsed.needle();
        if parsed.needs_path && needle.is_none() {
            // Few folders fit, and entries are ruled out faster by their folder than by name.
            let best = self.scan_entries(limit, is_cancelled, words())?;
            return Some(best.into_sorted());
        }
        let loose = self.scan_loose(limit, words());
        // Names are sorted, and one that starts with the word beats any that only contains it.
        // While typing there are usually enough of those, and nothing else has to be read.
        if let Some(word) = parsed.leading_word() {
            let names = self.names.starting_with(self.sorted_names(), word);
            let best = loose.clone();
            let best = self.scan_names(names, Filter::Nothing, is_cancelled, words(), best)?;
            if best.floor() > ParsedQuery::MAX_SCORE_ELSEWHERE {
                return Some(best.into_sorted());
            }
        }
        let needle = needle.as_deref().map(Finder::new);
        let filter = needle.as_ref().map_or(Filter::Nothing, Filter::Text);
        let all = 0..self.sorted_names();
        let mut best = self.scan_names(all, filter, is_cancelled, words(), loose)?;
        if best.heap.is_empty() && parsed.has_positive_name_terms() && !parsed.needs_path {
            best = self.fuzzy_rank(parsed, limit, is_cancelled)?;
        }
        Some(best.into_sorted())
    }

    fn fuzzy_rank(
        &self,
        parsed: &ParsedQuery,
        limit: usize,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Option<Best> {
        let text = parsed.fuzzy_text();
        if text.len() < 2 {
            return Some(Best::new(limit));
        }
        let pattern = Pattern::parse(&text, CaseMatching::Ignore, Normalization::Smart);
        let is_plain = |byte: u8| byte.is_ascii() && !b"!^'$\\".contains(&byte);
        let words: Vec<&str> = text.split_ascii_whitespace().collect();
        let letters = text.bytes().all(is_plain).then_some(words.as_slice());
        let filter = match letters {
            Some(words) => Filter::Letters(letters_in(&words.concat())),
            None => Filter::Nothing,
        };
        let fuzzy = || FuzzyTest {
            parsed,
            pattern: &pattern,
            letters,
            matcher: Matcher::new(Config::DEFAULT),
            utf32: Vec::new(),
        };
        let all = 0..self.sorted_names();
        let loose = self.scan_loose(limit, fuzzy());
        self.scan_names(all, filter, is_cancelled, fuzzy(), loose)
    }

    /// Adds the best entries among these names. `None` when cancelled.
    fn scan_names<T: NameTest>(
        &self,
        names: Range<u32>,
        filter: Filter,
        is_cancelled: &dyn Fn() -> bool,
        mut test: T,
        mut best: Best,
    ) -> Option<Best> {
        for start in names.clone().step_by(BLOCK as usize) {
            if is_cancelled() {
                return None;
            }
            let names = start..names.end.min(start + BLOCK);
            let mut scan = |name| self.scan_name(name, &mut test, &mut best);
            match filter {
                Filter::Nothing => names.for_each(scan),
                Filter::Text(text) => self.names.containing(names, text, scan),
                Filter::Letters(wanted) => {
                    let letters = &self.names.letters[names.start as usize..names.end as usize];
                    for (name, letters) in names.zip(letters) {
                        if letters & wanted == wanted {
                            scan(name);
                        }
                    }
                }
            }
        }
        Some(best)
    }

    /// Looks at all entries one by one. `None` when cancelled.
    fn scan_entries<T: NameTest>(
        &self,
        limit: usize,
        is_cancelled: &dyn Fn() -> bool,
        mut test: T,
    ) -> Option<Best> {
        let mut best = Best::new(limit);
        for idx in 0..self.nodes.len() as u32 {
            if idx.is_multiple_of(BLOCK) && is_cancelled() {
                return None;
            }
            if let Some(place) = test.place(self, idx)
                && let Some(score) = test.score(self, self.nodes[idx as usize].name())
            {
                best.add(score + place, idx);
            }
        }
        Some(best)
    }

    #[inline]
    fn scan_name<T: NameTest>(&self, name: u32, test: &mut T, best: &mut Best) {
        let Some(score) = test.score(self, name) else {
            return;
        };
        if score + T::MAX_PLACE < best.floor() {
            return;
        }
        for idx in self.group(name) {
            if let Some(place) = test.place(self, idx) {
                best.add(score + place, idx);
            }
        }
    }

    fn scan_loose<T: NameTest>(&self, limit: usize, mut test: T) -> Best {
        let mut best = Best::new(limit);
        for idx in self.loose_nodes() {
            let name = self.nodes[idx as usize].name();
            if let Some(score) = test.score(self, name)
                && let Some(place) = test.place(self, idx)
            {
                best.add(score + place, idx);
            }
        }
        best
    }
}

#[inline]
fn has_letters_in_order(name: &[u8], letters: &[u8]) -> bool {
    let mut missing = letters.iter();
    let Some(mut next) = missing.next() else {
        return true;
    };
    for letter in name {
        if letter == next {
            match missing.next() {
                Some(letter) => next = letter,
                None => return true,
            }
        }
    }
    false
}
