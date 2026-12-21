use super::{FileArena, FileHit, path_filter::PathFilterCache};
use crate::indexer::query::{
    ParsedQuery, contains_ascii_ci, is_word_boundary_match_ascii_ci, starts_with_ascii_ci,
};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const PARALLEL_SEARCH_THRESHOLD: usize = 65_536;
const EARLY_BOUND_PLAIN_MAX: i64 = 13_400;
const EARLY_BOUND_WORD_MAX: i64 = 19_400;

thread_local! {
    static ARENA_MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

#[derive(Clone, Copy)]
struct EarlyLiteral<'a> {
    lit: &'a str,
    b0_lo: u8,
    b0_hi: u8,
}

fn early_literal(parsed: &ParsedQuery) -> Option<EarlyLiteral<'_>> {
    if parsed.needs_path || parsed.terms.len() != 1 {
        return None;
    }
    let term = &parsed.terms[0];
    if term.negated || term.match_path {
        return None;
    }
    let lit = term.pattern.as_literal()?;
    if lit.is_empty() || !lit.is_ascii() {
        return None;
    }
    let b0_lo = lit.as_bytes()[0];
    let b0_hi = b0_lo.to_ascii_uppercase();
    Some(EarlyLiteral { lit, b0_lo, b0_hi })
}

struct SearchCtx<'p, 'c> {
    parsed: &'p ParsedQuery,
    cap: usize,
    path_cache: Option<&'c PathFilterCache<'p>>,
    early: Option<EarlyLiteral<'p>>,
}

pub(super) fn search_thread_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 6)
}

#[inline]
fn push_candidate(heap: &mut BinaryHeap<Reverse<(i64, u32)>>, cap: usize, score: i64, idx: u32) {
    if heap.len() < cap {
        heap.push(Reverse((score, idx)));
    } else if let Some(Reverse((min_score, _))) = heap.peek().copied()
        && score > min_score
    {
        heap.pop();
        heap.push(Reverse((score, idx)));
    }
}

#[inline]
fn is_ascii_subsequence_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let mut ni = 0usize;
    for &b in haystack {
        if ni == needle.len() {
            return true;
        }
        if b.eq_ignore_ascii_case(&needle[ni]) {
            ni += 1;
        }
    }
    ni == needle.len()
}

impl FileArena {
    pub fn search<F>(&self, raw_query: &str, limit: usize, is_cancelled: F) -> Vec<FileHit>
    where
        F: Fn() -> bool,
    {
        let parsed = ParsedQuery::parse(raw_query);
        if parsed.is_empty() || limit == 0 || self.nodes.is_empty() {
            return Vec::new();
        }
        if is_cancelled() {
            return Vec::new();
        }

        let cap = limit.saturating_mul(4).max(128);
        let path_cache = if parsed.needs_path {
            let cancel = || is_cancelled();
            match self.build_path_filter(&parsed, &cancel) {
                Some(cache) => Some(cache),
                None => return Vec::new(),
            }
        } else {
            None
        };
        let early = early_literal(&parsed);
        let ctx = SearchCtx {
            parsed: &parsed,
            cap,
            path_cache: path_cache.as_ref(),
            early,
        };
        let mut candidates: BinaryHeap<Reverse<(i64, u32)>> =
            BinaryHeap::with_capacity(cap.min(256));

        if self.nodes.len() >= PARALLEL_SEARCH_THRESHOLD {
            let num_threads = search_thread_count();
            let len = self.nodes.len();
            let chunk_len = len.div_ceil(num_threads).max(1);
            let ranges: Vec<Range<usize>> = (0..len)
                .step_by(chunk_len)
                .map(|start| start..(start + chunk_len).min(len))
                .collect();
            let stop = AtomicBool::new(false);
            let (main_heap, worker_heaps) = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(ranges.len().saturating_sub(1));
                for range in ranges.iter().skip(1) {
                    let ctx_ref = &ctx;
                    let stop_ref = &stop;
                    let range = range.clone();
                    handles.push(scope.spawn(move || {
                        let mut heap = BinaryHeap::with_capacity(cap.min(256));
                        let cancel = || stop_ref.load(Ordering::Relaxed);
                        self.search_scan_range(ctx_ref, range, &cancel, &mut heap);
                        heap
                    }));
                }
                let mut main_heap = BinaryHeap::with_capacity(cap.min(256));
                let main_cancel = || {
                    if is_cancelled() {
                        stop.store(true, Ordering::Relaxed);
                        true
                    } else {
                        false
                    }
                };
                self.search_scan_range(&ctx, ranges[0].clone(), &main_cancel, &mut main_heap);
                while handles.iter().any(|handle| !handle.is_finished()) {
                    if is_cancelled() {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    std::thread::yield_now();
                }
                let worker_heaps: Vec<_> = handles
                    .into_iter()
                    .filter_map(|handle| handle.join().ok())
                    .collect();
                (main_heap, worker_heaps)
            });
            if stop.load(Ordering::Relaxed) {
                return Vec::new();
            }
            for Reverse(item) in main_heap
                .into_iter()
                .chain(worker_heaps.into_iter().flatten())
            {
                push_candidate(&mut candidates, cap, item.0, item.1);
            }
        } else {
            let cancel = || is_cancelled();
            self.search_scan_range(&ctx, 0..self.nodes.len(), &cancel, &mut candidates);
        }

        if candidates.is_empty()
            && parsed.has_positive_name_terms()
            && !parsed.needs_path
            && !is_cancelled()
        {
            self.fuzzy_fallback_search(&parsed, limit, &is_cancelled, &mut candidates);
        }

        let mut candidates: Vec<(i64, u32)> =
            candidates.into_iter().map(|Reverse(item)| item).collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        candidates.truncate(limit);

        candidates
            .into_iter()
            .filter_map(|(score, idx)| {
                let node = *self.nodes.get(idx as usize)?;
                let path = self.reconstruct_path(idx);
                if path.is_empty() {
                    return None;
                }
                let name = self.node_name(node).to_string();
                Some(FileHit {
                    name,
                    path,
                    is_dir: node.is_dir(),
                    score,
                })
            })
            .collect()
    }

    fn search_scan_range(
        &self,
        ctx: &SearchCtx<'_, '_>,
        range: Range<usize>,
        is_cancelled: &dyn Fn() -> bool,
        out: &mut BinaryHeap<Reverse<(i64, u32)>>,
    ) {
        let parsed = ctx.parsed;
        let cap = ctx.cap;
        let mut name_scratch = String::with_capacity(128);
        let mut path_scratch = String::with_capacity(256);

        for idx in range {
            if (idx & 0xFFF) == 0 && is_cancelled() {
                out.clear();
                return;
            }
            let node = self.nodes[idx];
            if !node.is_alive() {
                continue;
            }
            let raw_name = self.node_name(node);
            let is_ascii = node.is_ascii();
            let is_dir = node.is_dir();
            let ext_hash = node.ext_hash();
            let depth = node.depth();
            let idx_u32 = idx as u32;

            if let Some(early) = ctx.early
                && is_ascii
            {
                if !parsed.matches_kind_and_ext(ext_hash, is_dir, raw_name, true) {
                    continue;
                }
                let bytes = raw_name.as_bytes();
                if bytes.is_empty() {
                    continue;
                }
                let lit_bytes = early.lit.as_bytes();
                if out.len() >= cap
                    && let Some(Reverse((min_score, _))) = out.peek().copied()
                {
                    if min_score >= EARLY_BOUND_WORD_MAX {
                        let first = bytes[0];
                        if first != early.b0_lo && first != early.b0_hi {
                            continue;
                        }
                        if !starts_with_ascii_ci(bytes, lit_bytes) {
                            continue;
                        }
                        let score = parsed.score_candidate_ascii_ci(raw_name, is_dir, depth);
                        push_candidate(out, cap, score, idx_u32);
                        continue;
                    }
                    if min_score >= EARLY_BOUND_PLAIN_MAX {
                        if !contains_ascii_ci(bytes, lit_bytes) {
                            continue;
                        }
                        if !starts_with_ascii_ci(bytes, lit_bytes)
                            && !is_word_boundary_match_ascii_ci(bytes, lit_bytes)
                        {
                            continue;
                        }
                        let score = parsed.score_candidate_ascii_ci(raw_name, is_dir, depth);
                        push_candidate(out, cap, score, idx_u32);
                        continue;
                    }
                }
                if !contains_ascii_ci(bytes, lit_bytes) {
                    continue;
                }
                let score = parsed.score_candidate_ascii_ci(raw_name, is_dir, depth);
                push_candidate(out, cap, score, idx_u32);
                continue;
            }

            if !parsed.matches_name_raw(raw_name, is_ascii, ext_hash, is_dir, &mut name_scratch) {
                continue;
            }
            if parsed.needs_path {
                let Some(cache) = ctx.path_cache else {
                    continue;
                };
                if !self.matches_path_cached(
                    parsed,
                    cache,
                    idx_u32,
                    node,
                    raw_name,
                    is_ascii,
                    &name_scratch,
                    &mut path_scratch,
                ) {
                    continue;
                }
            }
            let score = if is_ascii {
                parsed.score_candidate_ascii_ci(raw_name, is_dir, depth)
            } else {
                parsed.score_candidate(name_scratch.as_str(), is_dir, depth)
            };
            push_candidate(out, cap, score, idx_u32);
        }
    }

    fn fuzzy_fallback_search<F>(
        &self,
        parsed: &ParsedQuery,
        limit: usize,
        is_cancelled: &F,
        out: &mut BinaryHeap<Reverse<(i64, u32)>>,
    ) where
        F: Fn() -> bool,
    {
        if parsed.needs_path {
            return;
        }
        out.clear();
        let joined: String = parsed
            .terms
            .iter()
            .filter(|t| !t.negated && !t.match_path)
            .filter_map(|t| t.pattern.as_literal())
            .collect::<Vec<_>>()
            .join(" ");
        if joined.len() < 2 {
            return;
        }
        let pattern = Pattern::parse(&joined, CaseMatching::Ignore, Normalization::Smart);
        let prefilter_words: Option<Vec<&str>> = if joined.is_ascii() {
            let mut words = Vec::new();
            let mut ok = true;
            for word in joined.split_ascii_whitespace() {
                if word.is_empty() {
                    continue;
                }
                if word
                    .as_bytes()
                    .iter()
                    .any(|&b| matches!(b, b'!' | b'^' | b'\'' | b'$' | b'\\'))
                {
                    ok = false;
                    break;
                }
                words.push(word);
            }
            ok.then_some(words)
        } else {
            None
        };
        let prefilter = prefilter_words.as_deref();
        let cap = limit.saturating_mul(2).max(64);

        if self.nodes.len() >= PARALLEL_SEARCH_THRESHOLD {
            let num_threads = search_thread_count();
            let len = self.nodes.len();
            let chunk_len = len.div_ceil(num_threads).max(1);
            let ranges: Vec<Range<usize>> = (0..len)
                .step_by(chunk_len)
                .map(|start| start..(start + chunk_len).min(len))
                .collect();
            let stop = AtomicBool::new(false);
            let (main_heap, worker_heaps) = std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(ranges.len().saturating_sub(1));
                for range in ranges.iter().skip(1) {
                    let stop_ref = &stop;
                    let pattern_ref = &pattern;
                    let range = range.clone();
                    handles.push(scope.spawn(move || {
                        let mut heap = BinaryHeap::with_capacity(cap.min(256));
                        let cancel = || stop_ref.load(Ordering::Relaxed);
                        self.fuzzy_scan_range(
                            parsed,
                            pattern_ref,
                            prefilter,
                            cap,
                            range,
                            &cancel,
                            &mut heap,
                        );
                        heap
                    }));
                }
                let mut main_heap = BinaryHeap::with_capacity(cap.min(256));
                let main_cancel = || {
                    if is_cancelled() {
                        stop.store(true, Ordering::Relaxed);
                        true
                    } else {
                        false
                    }
                };
                self.fuzzy_scan_range(
                    parsed,
                    &pattern,
                    prefilter,
                    cap,
                    ranges[0].clone(),
                    &main_cancel,
                    &mut main_heap,
                );
                while handles.iter().any(|handle| !handle.is_finished()) {
                    if is_cancelled() {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    std::thread::yield_now();
                }
                let worker_heaps: Vec<_> = handles
                    .into_iter()
                    .filter_map(|handle| handle.join().ok())
                    .collect();
                (main_heap, worker_heaps)
            });
            if stop.load(Ordering::Relaxed) {
                out.clear();
                return;
            }
            for Reverse(item) in main_heap
                .into_iter()
                .chain(worker_heaps.into_iter().flatten())
            {
                push_candidate(out, cap, item.0, item.1);
            }
            return;
        }

        let cancel = || is_cancelled();
        self.fuzzy_scan_range(
            parsed,
            &pattern,
            prefilter,
            cap,
            0..self.nodes.len(),
            &cancel,
            out,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn fuzzy_scan_range(
        &self,
        parsed: &ParsedQuery,
        pattern: &Pattern,
        prefilter: Option<&[&str]>,
        cap: usize,
        range: Range<usize>,
        is_cancelled: &dyn Fn() -> bool,
        out: &mut BinaryHeap<Reverse<(i64, u32)>>,
    ) {
        let mut utf32_buf = Vec::new();
        let mut lower_scratch = String::with_capacity(128);

        ARENA_MATCHER.with(|cell| {
            for idx in range {
                if (idx & 0x7FF) == 0 && is_cancelled() {
                    out.clear();
                    return;
                }
                let node = self.nodes[idx];
                if !node.is_alive() {
                    continue;
                }
                let is_dir = node.is_dir();
                let raw_name = self.node_name(node);
                let is_ascii = node.is_ascii();
                if !parsed.matches_kind_and_ext(node.ext_hash(), is_dir, raw_name, is_ascii) {
                    continue;
                }

                let mut rejected = false;
                if is_ascii {
                    for term in &parsed.terms {
                        if term.match_path {
                            continue;
                        }
                        if term.negated {
                            if term.pattern.matches_ascii_ci(raw_name) {
                                rejected = true;
                                break;
                            }
                        } else if term.pattern.as_literal().is_none()
                            && !term.pattern.matches_ascii_ci(raw_name)
                        {
                            rejected = true;
                            break;
                        }
                    }
                } else {
                    lower_scratch.clear();
                    for ch in raw_name.chars() {
                        for lc in ch.to_lowercase() {
                            lower_scratch.push(lc);
                        }
                    }
                    for term in &parsed.terms {
                        if term.match_path {
                            continue;
                        }
                        let matched = term.pattern.matches(lower_scratch.as_str());
                        if term.negated {
                            if matched {
                                rejected = true;
                                break;
                            }
                        } else if term.pattern.as_literal().is_none() && !matched {
                            rejected = true;
                            break;
                        }
                    }
                }
                if rejected {
                    continue;
                }

                if is_ascii && let Some(words) = prefilter {
                    let hay = raw_name.as_bytes();
                    let mut subseq = true;
                    for word in words {
                        if !is_ascii_subsequence_ci(hay, word.as_bytes()) {
                            subseq = false;
                            break;
                        }
                    }
                    if !subseq {
                        continue;
                    }
                }

                let hay = if is_ascii {
                    raw_name
                } else {
                    lower_scratch.as_str()
                };
                if let Some(s) =
                    pattern.score(Utf32Str::new(hay, &mut utf32_buf), &mut cell.borrow_mut())
                {
                    let score = i64::from(s) * 10 - i64::from(node.depth()) * 100;
                    push_candidate(out, cap, score, idx as u32);
                }
            }
        });
    }
}
