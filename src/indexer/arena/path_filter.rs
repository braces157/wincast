use super::search::{PARALLEL_SEARCH_THRESHOLD, search_thread_count};
use super::{FileArena, FileNode, NO_PARENT};
use crate::indexer::query::{ParsedQuery, contains_ascii_ci, starts_with_ascii_ci};
use std::sync::atomic::{AtomicBool, Ordering};

const DIR_HAS_LIT: u8 = 1 << 0;
const DIR_BOUNDARY_OK: u8 = 1 << 1;

struct LiteralPathTerm<'a> {
    lit: &'a str,
    dir_part: Option<&'a str>,
    file_part: &'a str,
    dir_flags: Vec<u8>,
}

pub(super) struct PathFilterCache<'a> {
    positive: Vec<LiteralPathTerm<'a>>,
    negative: Vec<LiteralPathTerm<'a>>,
    wildcard_terms: Vec<&'a crate::indexer::query::QueryTerm>,
}

impl FileArena {
    pub(super) fn build_path_filter<'a>(
        &self,
        parsed: &'a ParsedQuery,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Option<PathFilterCache<'a>> {
        let mut positive = Vec::new();
        let mut negative = Vec::new();
        let mut wildcard_terms = Vec::new();
        for term in &parsed.terms {
            if !term.match_path {
                continue;
            }
            if let Some(lit) = term.pattern.as_literal() {
                let (dir_part, file_part) = match lit.rsplit_once('\\') {
                    Some((dir_part, file_part)) => (Some(dir_part), file_part),
                    None => (None, lit),
                };
                let dir_flags = self.compute_dir_flags(lit, dir_part, file_part, is_cancelled)?;
                let planned = LiteralPathTerm {
                    lit,
                    dir_part,
                    file_part,
                    dir_flags,
                };
                if term.negated {
                    negative.push(planned);
                } else {
                    positive.push(planned);
                }
            } else {
                wildcard_terms.push(term);
            }
        }
        Some(PathFilterCache {
            positive,
            negative,
            wildcard_terms,
        })
    }

    fn compute_dir_flags(
        &self,
        lit: &str,
        dir_part: Option<&str>,
        file_part: &str,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Option<Vec<u8>> {
        let len = self.nodes.len();
        if len == 0 {
            return Some(Vec::new());
        }
        let mut boundary_flags = Vec::new();
        if let Some(dir_part) = dir_part {
            let mut flags = vec![0u8; len];
            let compute = |idx: usize| -> u8 {
                if self.path_boundary_ends_with_ci(idx as u32, dir_part) {
                    1
                } else {
                    0
                }
            };
            if !self.fill_dir_flags(&mut flags, &compute, is_cancelled) {
                return None;
            }
            boundary_flags = flags;
        }
        let mut contains_flags = vec![0u8; len];
        let compute = |idx: usize| -> u8 {
            let contains = self.dir_contains_lit(idx, lit, dir_part, file_part, &boundary_flags);
            let boundary = if dir_part.is_some() {
                boundary_flags[idx] << 1
            } else {
                0
            };
            contains | boundary
        };
        if !self.fill_dir_flags(&mut contains_flags, &compute, is_cancelled) {
            return None;
        }
        Some(contains_flags)
    }

    fn fill_dir_flags<F>(
        &self,
        flags: &mut [u8],
        compute: &F,
        is_cancelled: &dyn Fn() -> bool,
    ) -> bool
    where
        F: Fn(usize) -> u8 + Sync,
    {
        let len = self.nodes.len();
        if len < PARALLEL_SEARCH_THRESHOLD {
            for (idx, flag) in flags.iter_mut().enumerate().take(len) {
                if (idx & 0xFFF) == 0 && is_cancelled() {
                    return false;
                }
                if self.nodes[idx].is_dir() {
                    *flag = compute(idx);
                }
            }
            return true;
        }
        let num_threads = search_thread_count();
        let chunk_len = len.div_ceil(num_threads).max(1);
        let stop = AtomicBool::new(false);
        let cancelled = std::thread::scope(|scope| {
            let mut flag_chunks = flags.chunks_mut(chunk_len);
            let node_chunks: Vec<&[FileNode]> = self.nodes.chunks(chunk_len).collect();
            let first_flag = flag_chunks.next().unwrap();
            let mut handles = Vec::with_capacity(node_chunks.len().saturating_sub(1));
            for ((chunk_idx, nodes_chunk), flag_chunk) in
                node_chunks.iter().enumerate().skip(1).zip(flag_chunks)
            {
                let start = chunk_idx * chunk_len;
                let stop_ref = &stop;
                let nodes_chunk: &[FileNode] = nodes_chunk;
                handles.push(scope.spawn(move || {
                    for (local_idx, node) in nodes_chunk.iter().enumerate() {
                        if (local_idx & 0xFFF) == 0 && stop_ref.load(Ordering::Relaxed) {
                            return;
                        }
                        if node.is_dir() {
                            flag_chunk[local_idx] = compute(start + local_idx);
                        }
                    }
                }));
            }
            for (local_idx, node) in node_chunks[0].iter().enumerate() {
                if (local_idx & 0xFFF) == 0 && is_cancelled() {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
                if node.is_dir() {
                    first_flag[local_idx] = compute(local_idx);
                }
            }
            while handles.iter().any(|handle| !handle.is_finished()) {
                if is_cancelled() {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
                std::thread::yield_now();
            }
            for handle in handles {
                let _ = handle.join();
            }
            stop.load(Ordering::Relaxed)
        });
        !cancelled
    }

    fn path_boundary_ends_with_ci(&self, idx: u32, needle_lower: &str) -> bool {
        if self.nodes.get(idx as usize).is_none() {
            return false;
        }
        if needle_lower.is_empty() {
            return true;
        }
        let needle = needle_lower.as_bytes();
        let mut need = needle.len();
        let mut cur = idx;
        let mut steps = 0usize;
        while cur != NO_PARENT && steps < 96 {
            let Some(node) = self.nodes.get(cur as usize).copied() else {
                return false;
            };
            let name = self.node_name(node);
            if !node.is_ascii() {
                let mut path = String::new();
                self.reconstruct_lower_path_into(idx, &mut path);
                let boundary = path.strip_suffix('\\').unwrap_or(&path);
                return boundary.ends_with(needle_lower);
            }
            let mut name_bytes = name.as_bytes();
            if name_bytes.last() == Some(&b'\\') {
                name_bytes = &name_bytes[..name_bytes.len() - 1];
            }
            let mut pos = name_bytes.len();
            while need > 0 && pos > 0 {
                if !name_bytes[pos - 1].eq_ignore_ascii_case(&needle[need - 1]) {
                    return false;
                }
                pos -= 1;
                need -= 1;
            }
            if need == 0 {
                return true;
            }
            cur = node.parent;
            if cur == NO_PARENT {
                return false;
            }
            if needle[need - 1] != b'\\' {
                return false;
            }
            need -= 1;
            steps += 1;
        }
        need == 0
    }

    fn dir_contains_lit(
        &self,
        dir_idx: usize,
        lit: &str,
        dir_part: Option<&str>,
        file_part: &str,
        boundary_flags: &[u8],
    ) -> u8 {
        let mut cur = dir_idx as u32;
        let mut steps = 0usize;
        let mut lower_scratch = String::new();
        while cur != NO_PARENT && steps < 96 {
            let Some(node) = self.nodes.get(cur as usize).copied() else {
                break;
            };
            let name = self.node_name(node);
            let (name_has_lit, name_starts_file) = if node.is_ascii() {
                let nb = name.as_bytes();
                (
                    contains_ascii_ci(nb, lit.as_bytes()),
                    dir_part.is_some() && starts_with_ascii_ci(nb, file_part.as_bytes()),
                )
            } else {
                lower_scratch.clear();
                for ch in name.chars() {
                    for lc in ch.to_lowercase() {
                        lower_scratch.push(lc);
                    }
                }
                (
                    lower_scratch.contains(lit),
                    dir_part.is_some() && lower_scratch.starts_with(file_part),
                )
            };
            if name_has_lit {
                return 1;
            }
            if dir_part.is_some() && name_starts_file && node.parent != NO_PARENT {
                let p = node.parent;
                let parent_boundary = if let Some(pnode) = self.nodes.get(p as usize) {
                    if pnode.is_dir() {
                        boundary_flags.get(p as usize).copied().unwrap_or(0) != 0
                    } else {
                        dir_part.is_some_and(|dp| self.path_boundary_ends_with_ci(p, dp))
                    }
                } else {
                    false
                };
                if parent_boundary {
                    return 1;
                }
            }
            cur = node.parent;
            steps += 1;
        }
        0
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn matches_path_cached(
        &self,
        parsed: &ParsedQuery,
        cache: &PathFilterCache<'_>,
        idx: u32,
        node: FileNode,
        raw_name: &str,
        is_ascii: bool,
        lower_name: &str,
        path_scratch: &mut String,
    ) -> bool {
        let parent = node.parent;
        let parent_is_dir = parent != NO_PARENT
            && (parent as usize) < self.nodes.len()
            && self.nodes[parent as usize].is_dir();
        if raw_name.as_bytes().contains(&b'\\') || (parent != NO_PARENT && !parent_is_dir) {
            self.reconstruct_lower_path_into(idx, path_scratch);
            return parsed.matches_path(path_scratch.as_str());
        }
        for term in &cache.positive {
            if !self.literal_term_matches(term, parent, raw_name, is_ascii, lower_name) {
                return false;
            }
        }
        for term in &cache.negative {
            if self.literal_term_matches(term, parent, raw_name, is_ascii, lower_name) {
                return false;
            }
        }
        if !cache.wildcard_terms.is_empty() {
            self.reconstruct_lower_path_into(idx, path_scratch);
            return parsed.matches_path(path_scratch.as_str());
        }
        true
    }

    #[inline]
    fn literal_term_matches(
        &self,
        term: &LiteralPathTerm<'_>,
        parent: u32,
        raw_name: &str,
        is_ascii: bool,
        lower_name: &str,
    ) -> bool {
        if parent == NO_PARENT {
            return if is_ascii {
                contains_ascii_ci(raw_name.as_bytes(), term.lit.as_bytes())
            } else {
                lower_name.contains(term.lit)
            };
        }
        let flags = term.dir_flags.get(parent as usize).copied().unwrap_or(0);
        if (flags & DIR_HAS_LIT) != 0 {
            return true;
        }
        if is_ascii {
            let name = raw_name.as_bytes();
            match term.dir_part {
                None => contains_ascii_ci(name, term.lit.as_bytes()),
                Some(_) => {
                    (flags & DIR_BOUNDARY_OK) != 0
                        && starts_with_ascii_ci(name, term.file_part.as_bytes())
                }
            }
        } else {
            match term.dir_part {
                None => lower_name.contains(term.lit),
                Some(_) => (flags & DIR_BOUNDARY_OK) != 0 && lower_name.starts_with(term.file_part),
            }
        }
    }

    fn reconstruct_lower_path_into(&self, idx: u32, out: &mut String) {
        out.clear();
        let mut chain = [0u32; 96];
        let mut chain_len = 0usize;
        let mut cur = idx;
        while cur != NO_PARENT && chain_len < chain.len() {
            let Some(node) = self.nodes.get(cur as usize) else {
                break;
            };
            chain[chain_len] = cur;
            chain_len += 1;
            cur = node.parent;
        }
        for &node_idx in chain[..chain_len].iter().rev() {
            let Some(node) = self.nodes.get(node_idx as usize) else {
                continue;
            };
            let part = self.node_name(*node);
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            if node.is_ascii() {
                for &b in part.as_bytes() {
                    out.push(b.to_ascii_lowercase() as char);
                }
            } else {
                for ch in part.chars() {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
        }
    }
}
