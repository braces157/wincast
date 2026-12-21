use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
#[cfg(windows)]
use windows::core::PCWSTR;

use crate::indexer::query::{
    ParsedQuery, contains_ascii_ci, hash_ext_raw, is_word_boundary_match_ascii_ci,
    starts_with_ascii_ci,
};

const SNAPSHOT_MAGIC: &[u8; 4] = b"TCFX";
const SNAPSHOT_VERSION: u32 = 1;
pub const NO_PARENT: u32 = u32::MAX;
const FLAG_IS_DIR: u8 = 1 << 0;
const FLAG_ALIVE: u8 = 1 << 1;
const FLAG_NON_ASCII: u8 = 1 << 2;
const MAX_NAME_LEN: usize = 1023;
const MAX_DEPTH: u8 = 63;
const NAME_LEN_MASK: u32 = 0x3FF;
const EXT_HASH_SHIFT: u32 = 10;
const EXT_HASH_MASK: u32 = 0xFFF;
const DEPTH_SHIFT: u32 = 22;
const DEPTH_MASK: u32 = 0x3F;
const META_IS_DIR: u32 = 1 << 28;
const META_ALIVE: u32 = 1 << 29;
const META_NON_ASCII: u32 = 1 << 30;
const NAMES_INTERN_SLOTS: usize = 65_536;
const DIR_HAS_LIT: u8 = 1 << 0;
const DIR_BOUNDARY_OK: u8 = 1 << 1;
const PARALLEL_SEARCH_THRESHOLD: usize = 65_536;
const EARLY_BOUND_PLAIN_MAX: i64 = 13_400;
const EARLY_BOUND_WORD_MAX: i64 = 19_400;
static SNAPSHOT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static ARENA_MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(Config::DEFAULT));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub score: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeCursor {
    pub volume_id: u8,
    pub drive_letter: u8,
    pub journal_id: u64,
    pub next_usn: i64,
}

#[derive(Debug, Clone, Copy)]
struct FileNode {
    parent: u32,
    name_off: u32,
    meta: u32,
}

const _: () = assert!(std::mem::size_of::<FileNode>() == 12);

impl FileNode {
    #[inline]
    fn new(parent: u32, name_off: u32, name_len: u16, ext_hash: u16, flags: u8, depth: u8) -> Self {
        let meta = (u32::from(name_len) & NAME_LEN_MASK)
            | ((u32::from(ext_hash) & EXT_HASH_MASK) << EXT_HASH_SHIFT)
            | (u32::from(depth.min(MAX_DEPTH)) << DEPTH_SHIFT)
            | (if (flags & FLAG_IS_DIR) != 0 {
                META_IS_DIR
            } else {
                0
            })
            | (if (flags & FLAG_ALIVE) != 0 {
                META_ALIVE
            } else {
                0
            })
            | (if (flags & FLAG_NON_ASCII) != 0 {
                META_NON_ASCII
            } else {
                0
            });
        Self {
            parent,
            name_off,
            meta,
        }
    }

    #[inline]
    fn name_len(self) -> u16 {
        (self.meta & NAME_LEN_MASK) as u16
    }

    #[inline]
    fn set_name_len(&mut self, len: u16) {
        self.meta = (self.meta & !NAME_LEN_MASK) | (u32::from(len) & NAME_LEN_MASK);
    }

    #[inline]
    fn ext_hash(self) -> u16 {
        ((self.meta >> EXT_HASH_SHIFT) & EXT_HASH_MASK) as u16
    }

    #[inline]
    fn set_ext_hash(&mut self, ext_hash: u16) {
        self.meta = (self.meta & !(EXT_HASH_MASK << EXT_HASH_SHIFT))
            | ((u32::from(ext_hash) & EXT_HASH_MASK) << EXT_HASH_SHIFT);
    }

    #[inline]
    fn depth(self) -> u8 {
        ((self.meta >> DEPTH_SHIFT) & DEPTH_MASK) as u8
    }

    #[inline]
    fn set_depth(&mut self, depth: u8) {
        self.meta = (self.meta & !(DEPTH_MASK << DEPTH_SHIFT))
            | (u32::from(depth.min(MAX_DEPTH)) << DEPTH_SHIFT);
    }

    #[inline]
    fn is_dir(self) -> bool {
        (self.meta & META_IS_DIR) != 0
    }

    #[inline]
    fn set_dir(&mut self, is_dir: bool) {
        if is_dir {
            self.meta |= META_IS_DIR;
        } else {
            self.meta &= !META_IS_DIR;
        }
    }

    #[inline]
    fn is_alive(self) -> bool {
        (self.meta & META_ALIVE) != 0
    }

    #[inline]
    fn set_alive(&mut self, alive: bool) {
        if alive {
            self.meta |= META_ALIVE;
        } else {
            self.meta &= !META_ALIVE;
        }
    }

    #[inline]
    fn is_ascii(self) -> bool {
        (self.meta & META_NON_ASCII) == 0
    }

    #[inline]
    fn set_non_ascii(&mut self, non_ascii: bool) {
        if non_ascii {
            self.meta |= META_NON_ASCII;
        } else {
            self.meta &= !META_NON_ASCII;
        }
    }
}

/// Memory-compact per-volume FRN index:
/// - `sorted_frns` + `sorted_idxs` pack 12 bytes/entry with zero hash-table overhead.
/// - `delta` absorbs live USN inserts/updates/tombstones (`NO_PARENT`) after bulk load.
#[derive(Default)]
struct VolumeFrnTable {
    sorted_frns: Vec<u64>,
    sorted_idxs: Vec<u32>,
    delta: HashMap<u64, u32>,
}

impl VolumeFrnTable {
    #[inline]
    fn get(&self, frn: u64) -> Option<u32> {
        if let Some(&idx) = self.delta.get(&frn) {
            return (idx != NO_PARENT).then_some(idx);
        }
        let pos = self.sorted_frns.binary_search(&frn).ok()?;
        let idx = self.sorted_idxs[pos];
        (idx != NO_PARENT).then_some(idx)
    }

    #[inline]
    fn push_bulk(&mut self, frn: u64, idx: u32) {
        self.sorted_frns.push(frn);
        self.sorted_idxs.push(idx);
    }

    #[inline]
    fn insert(&mut self, frn: u64, idx: u32) {
        self.delta.insert(frn, idx);
    }

    #[inline]
    fn remove(&mut self, frn: u64) -> Option<u32> {
        let prev = self.get(frn)?;
        if self.sorted_frns.binary_search(&frn).is_ok() {
            self.delta.insert(frn, NO_PARENT);
        } else {
            self.delta.remove(&frn);
        }
        Some(prev)
    }

    fn finalize_sorted(&mut self) {
        if self.sorted_frns.is_empty() && self.delta.is_empty() {
            self.shrink_to_fit();
            return;
        }
        let total = self.sorted_frns.len() + self.delta.len();
        let mut pairs: Vec<(u64, u32)> = Vec::with_capacity(total);
        for (&frn, &idx) in self.sorted_frns.iter().zip(self.sorted_idxs.iter()) {
            if idx != NO_PARENT && !self.delta.contains_key(&frn) {
                pairs.push((frn, idx));
            }
        }
        for (frn, idx) in self.delta.drain() {
            if idx != NO_PARENT {
                pairs.push((frn, idx));
            }
        }
        pairs.sort_unstable_by_key(|&(frn, _)| frn);
        // Keep the latest entry if duplicate FRNs appeared during bulk insert.
        let mut write = 0usize;
        for read in 0..pairs.len() {
            if write > 0 && pairs[write - 1].0 == pairs[read].0 {
                pairs[write - 1].1 = pairs[read].1;
            } else {
                pairs[write] = pairs[read];
                write += 1;
            }
        }
        pairs.truncate(write);

        self.sorted_frns = Vec::with_capacity(pairs.len());
        self.sorted_idxs = Vec::with_capacity(pairs.len());
        for (frn, idx) in pairs {
            self.sorted_frns.push(frn);
            self.sorted_idxs.push(idx);
        }
        self.delta = HashMap::new();
        self.shrink_to_fit();
    }

    fn remap(&mut self, old_to_new: &[u32]) {
        let mut pairs: Vec<(u64, u32)> =
            Vec::with_capacity(self.sorted_frns.len() + self.delta.len());
        for (&frn, &old_idx) in self.sorted_frns.iter().zip(self.sorted_idxs.iter()) {
            if self.delta.contains_key(&frn) {
                continue;
            }
            if let Some(&new_idx) = old_to_new.get(old_idx as usize)
                && new_idx != NO_PARENT
            {
                pairs.push((frn, new_idx));
            }
        }
        for (frn, old_idx) in self.delta.drain() {
            if old_idx != NO_PARENT
                && let Some(&new_idx) = old_to_new.get(old_idx as usize)
                && new_idx != NO_PARENT
            {
                pairs.push((frn, new_idx));
            }
        }
        pairs.sort_unstable_by_key(|&(frn, _)| frn);
        self.sorted_frns = Vec::with_capacity(pairs.len());
        self.sorted_idxs = Vec::with_capacity(pairs.len());
        for (frn, idx) in pairs {
            self.sorted_frns.push(frn);
            self.sorted_idxs.push(idx);
        }
        self.delta = HashMap::new();
        self.shrink_to_fit();
    }

    fn remove_matching_idx(&mut self, target_idx: u32) {
        let mut to_tombstone = Vec::new();
        for (&frn, &idx) in &self.delta {
            if idx == target_idx {
                to_tombstone.push(frn);
            }
        }
        for frn in to_tombstone {
            if self.sorted_frns.binary_search(&frn).is_ok() {
                self.delta.insert(frn, NO_PARENT);
            } else {
                self.delta.remove(&frn);
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.sorted_frns.is_empty() && self.delta.is_empty()
    }

    fn shrink_to_fit(&mut self) {
        self.sorted_frns.shrink_to_fit();
        self.sorted_idxs.shrink_to_fit();
        self.delta.shrink_to_fit();
    }
}

#[derive(Default)]
struct FrnStore {
    volumes: Vec<VolumeFrnTable>,
}

impl FrnStore {
    #[inline]
    fn get(&self, volume_id: u8, frn: u64) -> Option<u32> {
        self.volumes.get(volume_id as usize)?.get(frn)
    }

    #[inline]
    fn ensure_vol(&mut self, volume_id: u8) -> &mut VolumeFrnTable {
        let idx = volume_id as usize;
        if self.volumes.len() <= idx {
            self.volumes.resize_with(idx + 1, VolumeFrnTable::default);
        }
        &mut self.volumes[idx]
    }

    #[inline]
    fn push_bulk(&mut self, volume_id: u8, frn: u64, idx: u32) {
        self.ensure_vol(volume_id).push_bulk(frn, idx);
    }

    #[inline]
    fn insert(&mut self, volume_id: u8, frn: u64, idx: u32) {
        self.ensure_vol(volume_id).insert(frn, idx);
    }

    #[inline]
    fn remove(&mut self, volume_id: u8, frn: u64) -> Option<u32> {
        self.volumes.get_mut(volume_id as usize)?.remove(frn)
    }

    fn finalize_sorted(&mut self) {
        for v in &mut self.volumes {
            v.finalize_sorted();
        }
        self.volumes.shrink_to_fit();
    }

    fn remap(&mut self, old_to_new: &[u32]) {
        for v in &mut self.volumes {
            v.remap(old_to_new);
        }
        self.volumes.shrink_to_fit();
    }

    fn remove_matching_idx_all(&mut self, idx: u32) {
        for v in &mut self.volumes {
            v.remove_matching_idx(idx);
        }
    }

    fn is_empty(&self) -> bool {
        self.volumes.iter().all(|v| v.is_empty())
    }

    fn shrink_to_fit(&mut self) {
        for v in &mut self.volumes {
            v.shrink_to_fit();
        }
        self.volumes.shrink_to_fit();
    }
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

struct LiteralPathTerm<'a> {
    lit: &'a str,
    dir_part: Option<&'a str>,
    file_part: &'a str,
    dir_flags: Vec<u8>,
}

struct PathFilterCache<'a> {
    positive: Vec<LiteralPathTerm<'a>>,
    negative: Vec<LiteralPathTerm<'a>>,
    wildcard_terms: Vec<&'a crate::indexer::query::QueryTerm>,
}

fn search_thread_count() -> usize {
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

pub struct FileArena {
    nodes: Vec<FileNode>,
    names: Vec<u8>,
    alive_count: usize,
    frn_store: FrnStore,
    path_index: HashMap<u64, u32>,
    names_intern: Option<Box<[(u32, u16); NAMES_INTERN_SLOTS]>>,
    pub cursors: Vec<VolumeCursor>,
    pub roots: Vec<String>,
}

impl Default for FileArena {
    fn default() -> Self {
        Self::new()
    }
}

impl FileArena {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            names: Vec::new(),
            alive_count: 0,
            frn_store: FrnStore::default(),
            path_index: HashMap::new(),
            names_intern: None,
            cursors: Vec::new(),
            roots: Vec::new(),
        }
    }

    pub fn with_capacity(est_nodes: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(est_nodes),
            names: Vec::with_capacity(est_nodes.saturating_mul(22)),
            alive_count: 0,
            frn_store: FrnStore::default(),
            path_index: HashMap::new(),
            names_intern: None,
            cursors: Vec::new(),
            roots: Vec::new(),
        }
    }

    pub fn alive_count(&self) -> usize {
        self.alive_count
    }

    pub fn total_slots(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub(crate) fn get_frn(&self, volume_id: u8, frn: u64) -> Option<u32> {
        let idx = self.frn_store.get(volume_id, frn)?;
        self.nodes
            .get(idx as usize)
            .is_some_and(|n| n.is_alive())
            .then_some(idx)
    }

    #[inline]
    pub(crate) fn contains_frn(&self, volume_id: u8, frn: u64) -> bool {
        self.get_frn(volume_id, frn).is_some()
    }

    #[inline]
    pub(crate) fn node_depth(&self, idx: u32) -> u8 {
        self.nodes.get(idx as usize).map(|n| n.depth()).unwrap_or(0)
    }

    pub fn add_root(&mut self, root_path: &str, volume_id: u8, frn: Option<u64>) -> u32 {
        let stored = canonicalize_path(root_path);
        if !self.roots.iter().any(|r| r.eq_ignore_ascii_case(&stored)) {
            self.roots.push(stored.clone());
        }
        if let Some(f) = frn
            && let Some(idx) = self.frn_store.get(volume_id, f)
        {
            let was_alive = self.nodes.get(idx as usize).is_some_and(|n| n.is_alive());
            if let Some(node) = self.nodes.get_mut(idx as usize) {
                node.set_alive(true);
                node.set_dir(true);
                node.parent = NO_PARENT;
                node.set_depth(0);
                node.set_ext_hash(0);
            }
            if !was_alive {
                self.alive_count += 1;
            }
            return idx;
        }
        let h = hash_path_lower(&stored);
        if let Some(&idx) = self.path_index.get(&h) {
            let was_alive = self.nodes.get(idx as usize).is_some_and(|n| n.is_alive());
            if let Some(node) = self.nodes.get_mut(idx as usize) {
                node.set_alive(true);
                node.set_dir(true);
                node.parent = NO_PARENT;
                node.set_depth(0);
                node.set_ext_hash(0);
            }
            if !was_alive {
                self.alive_count += 1;
            }
            if let Some(f) = frn {
                self.frn_store.insert(volume_id, f, idx);
            }
            return idx;
        }
        let idx = self.push_node(NO_PARENT, &stored, true, 0, volume_id);
        if let Some(f) = frn {
            self.frn_store.insert(volume_id, f, idx);
        } else {
            // Only track path_index for path-based (local walker) roots.
            self.path_index.insert(h, idx);
        }
        idx
    }

    pub fn add_child(
        &mut self,
        parent: u32,
        name: &str,
        is_dir: bool,
        volume_id: u8,
        frn: Option<u64>,
        track_path: bool,
    ) -> u32 {
        let depth = self
            .nodes
            .get(parent as usize)
            .map(|n| n.depth().saturating_add(1))
            .unwrap_or(1);
        let idx = self.push_node(parent, name, is_dir, depth, volume_id);
        if let Some(f) = frn {
            self.frn_store.insert(volume_id, f, idx);
        }
        if track_path {
            let full = self.reconstruct_path(idx);
            self.path_index.insert(hash_path_lower(&full), idx);
        }
        idx
    }

    /// Bulk-insert an NTFS node with known parent and depth, avoiding HashMap & path_index overhead.
    pub fn add_ntfs_node(
        &mut self,
        parent: u32,
        name: &str,
        is_dir: bool,
        depth: u8,
        volume_id: u8,
        frn: u64,
    ) -> u32 {
        let idx = self.push_node(parent, name, is_dir, depth, volume_id);
        if is_dir {
            self.frn_store.push_bulk(volume_id, frn, idx);
        }
        idx
    }

    /// Enable direct-mapped filename interning for the upcoming bulk NTFS load.
    pub fn begin_ntfs_bulk_load(&mut self) {
        self.names_intern = Some(Box::new([(0u32, 0u16); NAMES_INTERN_SLOTS]));
    }

    /// Sort and shrink bulk-loaded NTFS storage for minimal steady-state RAM.
    pub fn finalize_ntfs(&mut self) {
        self.names_intern = None;
        if self.nodes.len() > self.alive_count {
            self.compact();
        } else {
            self.frn_store.finalize_sorted();
            self.path_index.clear();
            self.path_index.shrink_to_fit();
            self.nodes.shrink_to_fit();
            self.names.shrink_to_fit();
            self.roots.shrink_to_fit();
            self.cursors.shrink_to_fit();
        }
    }

    pub fn upsert_by_frn(
        &mut self,
        volume_id: u8,
        frn: u64,
        parent_frn: u64,
        name: &str,
        is_dir: bool,
    ) -> u32 {
        let parent_lookup = self.get_frn(volume_id, parent_frn);
        if let Some(existing) = self.frn_store.get(volume_id, frn) {
            let current_parent = self
                .nodes
                .get(existing as usize)
                .map(|n| n.parent)
                .filter(|&parent| {
                    parent == NO_PARENT
                        || self
                            .nodes
                            .get(parent as usize)
                            .is_some_and(|n| n.is_alive())
                })
                .unwrap_or(NO_PARENT);
            let parent_idx = parent_lookup.unwrap_or(current_parent);
            let _ = self.update_node_name_and_parent(existing, parent_idx, name, is_dir);
            return existing;
        }
        let parent_idx = parent_lookup.unwrap_or(NO_PARENT);
        let depth = if parent_idx == NO_PARENT {
            1
        } else {
            self.nodes
                .get(parent_idx as usize)
                .map(|n| n.depth().saturating_add(1))
                .unwrap_or(1)
        };
        let idx = self.push_node(parent_idx, name, is_dir, depth, volume_id);
        self.frn_store.insert(volume_id, frn, idx);
        idx
    }

    pub fn remove_by_frn(&mut self, volume_id: u8, frn: u64) -> bool {
        if let Some(idx) = self.frn_store.remove(volume_id, frn) {
            self.remove_subtree(idx);
            return true;
        }
        false
    }

    fn find_node_by_parent_and_name(
        &self,
        parent_idx: u32,
        name: &str,
        is_dir: bool,
    ) -> Option<u32> {
        let capped = truncate_utf8(name, MAX_NAME_LEN);
        for (idx, node) in self.nodes.iter().enumerate() {
            if node.is_alive()
                && node.is_dir() == is_dir
                && node.parent == parent_idx
                && self.node_name(*node).eq_ignore_ascii_case(capped)
            {
                return Some(idx as u32);
            }
        }
        None
    }

    /// Remove a bulk-loaded (untracked) file by its parent FRN and filename.
    pub fn remove_by_parent_frn_and_name(
        &mut self,
        volume_id: u8,
        parent_frn: u64,
        name: &str,
    ) -> bool {
        let Some(parent_idx) = self.get_frn(volume_id, parent_frn) else {
            return false;
        };
        let Some(idx) = self.find_node_by_parent_and_name(parent_idx, name, false) else {
            return false;
        };
        self.mark_dead(idx);
        self.frn_store.remove_matching_idx_all(idx);
        true
    }

    /// Rename or move a bulk-loaded (untracked) file by parent FRNs and names.
    pub fn rename_file_by_parent_frn(
        &mut self,
        volume_id: u8,
        old_parent_frn: u64,
        old_name: &str,
        new_parent_frn: u64,
        new_name: &str,
    ) -> bool {
        let old_parent_idx = self.get_frn(volume_id, old_parent_frn);
        let new_parent_idx = self.get_frn(volume_id, new_parent_frn);
        let found =
            old_parent_idx.and_then(|p| self.find_node_by_parent_and_name(p, old_name, false));
        if let Some(idx) = found {
            if let Some(new_parent) = new_parent_idx
                && self.update_node_name_and_parent(idx, new_parent, new_name, false)
            {
                return true;
            }
            self.mark_dead(idx);
            self.frn_store.remove_matching_idx_all(idx);
            return true;
        }
        if let Some(old_parent) = old_parent_idx
            && self
                .find_node_by_parent_and_name(old_parent, old_name, true)
                .is_some()
        {
            return false;
        }
        let Some(new_parent) = new_parent_idx else {
            return false;
        };
        if self
            .find_node_by_parent_and_name(new_parent, new_name, false)
            .is_some()
        {
            return true;
        }
        let depth = self
            .nodes
            .get(new_parent as usize)
            .map(|n| n.depth().saturating_add(1))
            .unwrap_or(1);
        let _ = self.push_node(new_parent, new_name, false, depth, volume_id);
        true
    }

    pub fn resolve_unlinked_frns(&mut self, pending: &[(u8, u64, u64)]) {
        for &(vol, frn, parent_frn) in pending {
            let link = self
                .frn_store
                .get(vol, frn)
                .zip(self.frn_store.get(vol, parent_frn));
            if let Some((idx, p_idx)) = link
                && idx != p_idx
                && !self.node_has_ancestor(p_idx, idx)
                && let Some(node) = self.nodes.get_mut(idx as usize)
            {
                node.parent = p_idx;
            }
        }
        self.recompute_depths();
    }

    pub fn recompute_depths(&mut self) {
        let len = self.nodes.len();
        for i in 0..len {
            if !self.nodes[i].is_alive() {
                continue;
            }
            let mut depth: u8 = 0;
            let mut cur = self.nodes[i].parent;
            let mut steps = 0;
            while cur != NO_PARENT && steps < 96 {
                depth = depth.saturating_add(1);
                let Some(p) = self.nodes.get(cur as usize) else {
                    break;
                };
                cur = p.parent;
                steps += 1;
            }
            self.nodes[i].set_depth(depth);
        }
    }

    pub fn upsert_by_path(&mut self, full_path: &str, is_dir: bool, volume_id: u8) -> Option<u32> {
        let normalized = canonicalize_path(full_path);
        if normalized.is_empty() {
            return None;
        }
        let h = hash_path_lower(&normalized);
        if let Some(&idx) = self.path_index.get(&h)
            && let Some(old_node) = self.nodes.get(idx as usize).copied()
        {
            let was_alive = old_node.is_alive();
            let ext_hash = if is_dir {
                0
            } else if old_node.is_dir() {
                hash_ext_raw(self.node_name(old_node))
            } else {
                old_node.ext_hash()
            };
            if let Some(node) = self.nodes.get_mut(idx as usize) {
                node.set_alive(true);
                node.set_dir(is_dir);
                node.set_ext_hash(ext_hash);
            }
            if !was_alive {
                self.alive_count += 1;
            }
            return Some(idx);
        }
        if is_drive_prefix(normalized.trim_end_matches('\\')) {
            return Some(self.add_root(&normalized, volume_id, None));
        }
        let (parent_str, name) = normalized.rsplit_once('\\')?;
        if name.is_empty() {
            return None;
        }
        let parent_key = canonicalize_path(parent_str);
        let existing_parent = self
            .path_index
            .get(&hash_path_lower(&parent_key))
            .copied()
            .filter(|&p| self.nodes.get(p as usize).is_some_and(|n| n.is_alive()));
        let parent_idx = match existing_parent {
            Some(p) => {
                if let Some(node) = self.nodes.get_mut(p as usize) {
                    node.set_dir(true);
                    node.set_ext_hash(0);
                }
                p
            }
            None => self.upsert_by_path(&parent_key, true, volume_id)?,
        };
        let idx = self.add_child(parent_idx, name, is_dir, volume_id, None, false);
        self.path_index.insert(h, idx);
        Some(idx)
    }

    pub fn remove_by_path(&mut self, full_path: &str) -> bool {
        let normalized = canonicalize_path(full_path);
        if normalized.is_empty() {
            return false;
        }
        let h = hash_path_lower(&normalized);
        if let Some(idx) = self.path_index.get(&h).copied() {
            if self.path_index.get(&h) == Some(&idx) {
                self.path_index.remove(&h);
            }
            self.remove_subtree(idx);
            return true;
        }
        false
    }

    pub fn rename_by_path(&mut self, old_path: &str, new_path: &str, is_dir: bool, volume_id: u8) {
        let _ = self.rename_by_path_inner(old_path, new_path, is_dir, volume_id);
    }

    pub(crate) fn rename_by_path_changed(
        &mut self,
        old_path: &str,
        new_path: &str,
        is_dir: bool,
        volume_id: u8,
    ) -> bool {
        self.rename_by_path_inner(old_path, new_path, is_dir, volume_id)
    }

    fn rename_by_path_inner(
        &mut self,
        old_path: &str,
        new_path: &str,
        is_dir: bool,
        volume_id: u8,
    ) -> bool {
        let old_norm = canonicalize_path(old_path);
        let new_norm = canonicalize_path(new_path);
        if old_norm.is_empty() || new_norm.is_empty() {
            return false;
        }
        let old_h = hash_path_lower(&old_norm);
        let new_h = hash_path_lower(&new_norm);
        if old_norm == new_norm {
            if let Some(idx) = self.path_index.get(&old_h).copied() {
                let old_node = self.nodes.get(idx as usize).copied();
                if let Some(old_node) = old_node {
                    let ext_hash = if is_dir {
                        0
                    } else if old_node.is_dir() {
                        hash_ext_raw(self.node_name(old_node))
                    } else {
                        old_node.ext_hash()
                    };
                    if let Some(node) = self.nodes.get_mut(idx as usize) {
                        node.set_alive(true);
                        node.set_dir(is_dir);
                        node.set_ext_hash(ext_hash);
                    }
                    return true;
                }
            }
            return self.upsert_by_path(&new_norm, is_dir, volume_id).is_some();
        }
        if let Some(idx) = self.path_index.get(&old_h).copied() {
            let was_dir = self.nodes.get(idx as usize).is_some_and(|n| n.is_dir());
            if let Some((parent_str, new_name)) = new_norm.rsplit_once('\\')
                && !new_name.is_empty()
            {
                let parent_key = canonicalize_path(parent_str);
                let existing_parent = self
                    .path_index
                    .get(&hash_path_lower(&parent_key))
                    .copied()
                    .filter(|&p| self.nodes.get(p as usize).is_some_and(|n| n.is_alive()));
                let parent_idx = match existing_parent {
                    Some(parent_idx) => Some(parent_idx),
                    None => self.upsert_by_path(&parent_key, true, volume_id),
                };
                if let Some(parent_idx) = parent_idx
                    && self.update_node_name_and_parent(idx, parent_idx, new_name, is_dir)
                {
                    self.path_index.remove(&old_h);
                    self.path_index.insert(new_h, idx);
                    if is_dir || was_dir {
                        self.recompute_depths();
                        self.rebuild_path_index();
                    }
                    return true;
                }
            }
            self.remove_subtree(idx);
            return self.upsert_by_path(&new_norm, is_dir, volume_id).is_some();
        }
        self.upsert_by_path(&new_norm, is_dir, volume_id).is_some()
    }

    pub fn rebuild_path_index(&mut self) {
        self.path_index.clear();
        self.path_index.reserve(self.alive_count);
        for i in 0..self.nodes.len() {
            if !self.nodes[i].is_alive() {
                continue;
            }
            let full = self.reconstruct_path(i as u32);
            self.path_index.insert(hash_path_lower(&full), i as u32);
        }
    }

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
            let mut matcher = cell.borrow_mut();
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
                if let Some(s) = pattern.score(Utf32Str::new(hay, &mut utf32_buf), &mut matcher) {
                    let score = i64::from(s) * 10 - i64::from(node.depth()) * 100;
                    push_candidate(out, cap, score, idx as u32);
                }
            }
        });
    }

    fn build_path_filter<'a>(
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
    fn matches_path_cached(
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

    pub fn reconstruct_path(&self, idx: u32) -> String {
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
        if chain_len == 0 {
            return String::new();
        }
        let total_len: usize = chain[..chain_len]
            .iter()
            .filter_map(|&node_idx| self.nodes.get(node_idx as usize))
            .map(|node| self.node_name(*node).len() + 1)
            .sum();
        let mut out = String::with_capacity(total_len);
        for &node_idx in chain[..chain_len].iter().rev() {
            let Some(node) = self.nodes.get(node_idx as usize) else {
                continue;
            };
            let part = self.node_name(*node);
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(part);
        }
        out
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

    pub fn save_snapshot(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let (tmp, file) = {
            let mut attempts = 0usize;
            loop {
                let candidate = snapshot_temp_path(path);
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(file) => break (candidate, file),
                    Err(err)
                        if err.kind() == std::io::ErrorKind::AlreadyExists && attempts < 16 =>
                    {
                        attempts += 1;
                    }
                    Err(err) => {
                        return Err(anyhow::Error::new(err)
                            .context(format!("create {}", candidate.display())));
                    }
                }
            }
        };
        let write_result = (|| -> Result<()> {
            let mut w = BufWriter::new(file);
            let compacted =
                (self.nodes.len() > self.alive_count).then(|| self.compacted_snapshot_storage());
            let (nodes, names): (&[FileNode], &[u8]) = match &compacted {
                Some((nodes, names)) => (nodes.as_slice(), names.as_slice()),
                None => (self.nodes.as_slice(), self.names.as_slice()),
            };
            w.write_all(SNAPSHOT_MAGIC)?;
            w.write_all(&SNAPSHOT_VERSION.to_le_bytes())?;
            w.write_all(&(self.roots.len() as u32).to_le_bytes())?;
            for r in &self.roots {
                let b = r.as_bytes();
                w.write_all(&(b.len() as u32).to_le_bytes())?;
                w.write_all(b)?;
            }
            w.write_all(&(self.cursors.len() as u32).to_le_bytes())?;
            for c in &self.cursors {
                w.write_all(&[c.volume_id, c.drive_letter])?;
                w.write_all(&c.journal_id.to_le_bytes())?;
                w.write_all(&c.next_usn.to_le_bytes())?;
            }
            w.write_all(&(nodes.len() as u32).to_le_bytes())?;
            w.write_all(&(names.len() as u64).to_le_bytes())?;
            for n in nodes {
                w.write_all(&n.parent.to_le_bytes())?;
                w.write_all(&n.name_off.to_le_bytes())?;
                w.write_all(&n.name_len().to_le_bytes())?;
                w.write_all(&n.ext_hash().to_le_bytes())?;
                let snap_flags = (if n.is_dir() { FLAG_IS_DIR } else { 0 })
                    | (if n.is_alive() { FLAG_ALIVE } else { 0 });
                w.write_all(&[snap_flags, n.depth(), 0u8])?;
            }
            w.write_all(names)?;
            w.flush()?;
            w.get_ref().sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = replace_file_atomic(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    pub fn load_snapshot(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let file_len = file.metadata()?.len();
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        if &magic != SNAPSHOT_MAGIC {
            bail!("invalid snapshot magic");
        }
        let version = read_u32(&mut r)?;
        if version != SNAPSHOT_VERSION {
            bail!("unsupported snapshot version {version}");
        }
        let root_count = read_u32(&mut r)? as usize;
        if root_count > 1024 {
            bail!("excessive root count {root_count}");
        }
        let mut roots = Vec::with_capacity(root_count);
        for _ in 0..root_count {
            let len = read_u32(&mut r)? as usize;
            if len > 4096 {
                bail!("excessive root path len");
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf)?;
            roots.push(String::from_utf8(buf)?);
        }

        let cursor_count = read_u32(&mut r)? as usize;
        if cursor_count > 64 {
            bail!("excessive cursor count");
        }
        let mut cursors = Vec::with_capacity(cursor_count);
        for _ in 0..cursor_count {
            let mut hdr = [0u8; 2];
            r.read_exact(&mut hdr)?;
            let journal_id = read_u64(&mut r)?;
            let next_usn = read_i64(&mut r)?;
            cursors.push(VolumeCursor {
                volume_id: hdr[0],
                drive_letter: hdr[1],
                journal_id,
                next_usn,
            });
        }

        let node_count = read_u32(&mut r)? as usize;
        let names_len_u64 = read_u64(&mut r)?;
        let Ok(names_len) = usize::try_from(names_len_u64) else {
            bail!("snapshot names length exceeds addressable memory");
        };
        if node_count > 20_000_000 || names_len > 1_024 * 1_024 * 1_024 {
            bail!("snapshot exceeds safety bounds");
        }
        let Some(nodes_bytes) = (node_count as u64).checked_mul(15) else {
            bail!("snapshot node table size overflow");
        };
        let Some(declared_bytes) = nodes_bytes.checked_add(names_len_u64) else {
            bail!("snapshot payload size overflow");
        };
        let header_pos = r.stream_position()?;
        let remaining = file_len.saturating_sub(header_pos);
        if declared_bytes > remaining {
            bail!(
                "snapshot payload is truncated: declares {declared_bytes} bytes, only {remaining} remain"
            );
        }

        let mut raw_nodes: Vec<(u32, u32, u16, u8, u8)> = Vec::with_capacity(node_count);
        let mut alive_count = 0usize;
        for node_idx in 0..node_count {
            let mut rec = [0u8; 15];
            r.read_exact(&mut rec)?;
            let parent = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
            let name_off = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
            let name_len = u16::from_le_bytes([rec[8], rec[9]]);
            let flags = rec[12] & (FLAG_IS_DIR | FLAG_ALIVE);
            let depth = rec[13];
            if parent != NO_PARENT && (parent as usize >= node_count || parent == node_idx as u32) {
                bail!("corrupt parent index {parent} for node {node_idx}");
            }
            if (flags & FLAG_ALIVE) != 0 {
                alive_count += 1;
            }
            raw_nodes.push((parent, name_off, name_len, flags, depth));
        }

        let mut names = vec![0u8; names_len];
        r.read_exact(&mut names)?;

        let mut nodes = Vec::with_capacity(raw_nodes.len());
        for (parent, name_off, raw_name_len, mut flags, raw_depth) in raw_nodes {
            // Bulk NTFS loads can intern many nodes into the same byte range.
            let start = name_off as usize;
            let end = start.saturating_add(raw_name_len as usize);
            if end > names.len() {
                bail!("corrupt node name slice");
            }
            let raw_slice = &names[start..end];
            let capped_len = cap_utf8_bytes(raw_slice, MAX_NAME_LEN);
            let slice = std::str::from_utf8(raw_slice)?;
            let capped = &slice[..capped_len];
            let non_ascii = !slice.is_ascii();
            let ext_hash = if (flags & FLAG_IS_DIR) != 0 {
                0
            } else {
                hash_ext_raw(capped)
            };
            if non_ascii {
                flags |= FLAG_NON_ASCII;
            }
            nodes.push(FileNode::new(
                parent,
                name_off,
                capped_len as u16,
                ext_hash,
                flags,
                raw_depth,
            ));
        }
        validate_parent_graph(&nodes)?;

        let mut arena = Self {
            nodes,
            names,
            alive_count,
            frn_store: FrnStore::default(),
            path_index: HashMap::new(),
            names_intern: None,
            cursors,
            roots,
        };
        arena.rebuild_path_index();
        Ok(arena)
    }

    fn compacted_snapshot_storage(&self) -> (Vec<FileNode>, Vec<u8>) {
        let old_len = self.nodes.len();
        let mut old_to_new = vec![NO_PARENT; old_len];
        let mut alive_old = Vec::with_capacity(self.alive_count);
        for (old_idx, node) in self.nodes.iter().enumerate() {
            if !node.is_alive() {
                continue;
            }
            old_to_new[old_idx] = alive_old.len() as u32;
            alive_old.push(old_idx as u32);
        }
        let mut nodes = Vec::with_capacity(alive_old.len());
        let names_capacity = alive_old
            .iter()
            .map(|&old_idx| self.nodes[old_idx as usize].name_len() as usize)
            .sum::<usize>();
        let mut names = Vec::with_capacity(names_capacity);
        for old_idx in alive_old {
            let mut node = self.nodes[old_idx as usize];
            let name_start = node.name_off as usize;
            let name_end = name_start.saturating_add(node.name_len() as usize);
            let name_slice = self.names.get(name_start..name_end).unwrap_or(&[]);
            node.name_off = names.len() as u32;
            let name_len = name_slice.len().min(MAX_NAME_LEN) as u16;
            node.set_name_len(name_len);
            names.extend_from_slice(&name_slice[..name_len as usize]);
            if node.parent != NO_PARENT {
                node.parent = old_to_new
                    .get(node.parent as usize)
                    .copied()
                    .unwrap_or(NO_PARENT);
            }
            nodes.push(node);
        }
        (nodes, names)
    }

    pub fn compact(&mut self) {
        self.names_intern = None;
        let had_path_index = !self.path_index.is_empty();
        let old_len = self.nodes.len();
        if old_len == 0 {
            self.alive_count = 0;
            self.nodes.shrink_to_fit();
            self.names.shrink_to_fit();
            self.frn_store.shrink_to_fit();
            self.path_index.shrink_to_fit();
            self.roots.shrink_to_fit();
            self.cursors.shrink_to_fit();
            return;
        }

        let mut old_to_new = vec![NO_PARENT; old_len];
        let mut alive_old = Vec::with_capacity(self.alive_count);
        let mut names_capacity = 0usize;
        for (old_idx, node) in self.nodes.iter().enumerate() {
            if !node.is_alive() {
                continue;
            }
            old_to_new[old_idx] = alive_old.len() as u32;
            alive_old.push(old_idx as u32);
            names_capacity = names_capacity.saturating_add(node.name_len() as usize);
        }

        let old_nodes = std::mem::take(&mut self.nodes);
        let old_names = std::mem::take(&mut self.names);
        let mut new_nodes = Vec::with_capacity(alive_old.len());
        let mut new_names = Vec::with_capacity(names_capacity);

        for old_idx in alive_old {
            let mut node = old_nodes[old_idx as usize];
            let name_start = node.name_off as usize;
            let name_end = name_start.saturating_add(node.name_len() as usize);
            let name_slice = old_names.get(name_start..name_end).unwrap_or(&[]);
            node.name_off = new_names.len() as u32;
            let name_len = name_slice.len().min(MAX_NAME_LEN) as u16;
            node.set_name_len(name_len);
            new_names.extend_from_slice(&name_slice[..name_len as usize]);

            if node.parent != NO_PARENT {
                node.parent = old_to_new
                    .get(node.parent as usize)
                    .copied()
                    .unwrap_or(NO_PARENT);
            }
            new_nodes.push(node);
        }

        self.nodes = new_nodes;
        self.names = new_names;
        self.alive_count = self.nodes.len();
        if !self.frn_store.is_empty() {
            self.frn_store.remap(&old_to_new);
        }
        if had_path_index {
            self.path_index = HashMap::with_capacity(self.alive_count);
            self.rebuild_path_index();
        } else {
            self.path_index = HashMap::new();
        }
        self.recompute_depths();
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
        self.frn_store.shrink_to_fit();
        self.path_index.shrink_to_fit();
        self.roots.shrink_to_fit();
        self.cursors.shrink_to_fit();
    }

    fn push_node(
        &mut self,
        parent: u32,
        name: &str,
        is_dir: bool,
        depth: u8,
        _volume_id: u8,
    ) -> u32 {
        let (name_off, name_len, ext_hash, non_ascii) = self.intern_name(name, is_dir);
        let mut flags = FLAG_ALIVE;
        if is_dir {
            flags |= FLAG_IS_DIR;
        }
        if non_ascii {
            flags |= FLAG_NON_ASCII;
        }
        let idx = self.nodes.len() as u32;
        self.nodes.push(FileNode::new(
            parent, name_off, name_len, ext_hash, flags, depth,
        ));
        self.alive_count += 1;
        idx
    }

    fn update_node_name_and_parent(
        &mut self,
        idx: u32,
        parent: u32,
        name: &str,
        is_dir: bool,
    ) -> bool {
        let Some(old_node) = self.nodes.get(idx as usize).copied() else {
            return false;
        };
        if parent != NO_PARENT {
            if parent == idx || parent as usize >= self.nodes.len() {
                return false;
            }
            if !self
                .nodes
                .get(parent as usize)
                .is_some_and(|node| node.is_alive())
            {
                return false;
            }
            let mut cur = parent;
            let mut steps = 0usize;
            while cur != NO_PARENT && steps < 96 {
                if cur == idx {
                    return false;
                }
                let Some(node) = self.nodes.get(cur as usize) else {
                    return false;
                };
                cur = node.parent;
                steps += 1;
            }
            if cur != NO_PARENT {
                return false;
            }
        }

        let capped = truncate_utf8(name, MAX_NAME_LEN);
        let same_name = self.node_name(old_node) == capped;
        let (name_off, name_len, ext_hash, non_ascii) = if same_name {
            let ext_hash = if is_dir {
                0
            } else if !old_node.is_dir() && old_node.ext_hash() != 0 {
                old_node.ext_hash()
            } else {
                hash_ext_raw(capped)
            };
            (
                old_node.name_off,
                old_node.name_len(),
                ext_hash,
                !old_node.is_ascii(),
            )
        } else {
            self.intern_name(capped, is_dir)
        };
        let depth = if parent == NO_PARENT {
            1
        } else {
            self.nodes
                .get(parent as usize)
                .map(|n| n.depth().saturating_add(1))
                .unwrap_or(1)
        };
        let was_alive = old_node.is_alive();
        if let Some(node) = self.nodes.get_mut(idx as usize) {
            node.parent = parent;
            node.name_off = name_off;
            node.set_name_len(name_len);
            node.set_ext_hash(ext_hash);
            node.set_alive(true);
            node.set_dir(is_dir);
            node.set_non_ascii(non_ascii);
            node.set_depth(depth);
        }
        if !was_alive {
            self.alive_count += 1;
        }
        true
    }

    fn mark_dead(&mut self, idx: u32) {
        if let Some(node) = self.nodes.get_mut(idx as usize)
            && node.is_alive()
        {
            node.set_alive(false);
            self.alive_count = self.alive_count.saturating_sub(1);
        }
    }

    fn remove_subtree(&mut self, root_idx: u32) {
        let Some(root_node) = self.nodes.get(root_idx as usize).copied() else {
            return;
        };
        let mut dead_indices = vec![root_idx];
        if root_node.is_dir() {
            for node_idx in 0..self.nodes.len() {
                let node_idx = node_idx as u32;
                if node_idx == root_idx || !self.nodes[node_idx as usize].is_alive() {
                    continue;
                }
                if self.node_has_ancestor(node_idx, root_idx) {
                    dead_indices.push(node_idx);
                }
            }
        }
        let has_paths = !self.path_index.is_empty();
        for idx in dead_indices {
            let Some(node) = self.nodes.get(idx as usize).copied() else {
                continue;
            };
            if node.is_alive() {
                self.mark_dead(idx);
            }
            if has_paths {
                let path = self.reconstruct_path(idx);
                if !path.is_empty() {
                    let h = hash_path_lower(&path);
                    if self.path_index.get(&h) == Some(&idx) {
                        self.path_index.remove(&h);
                    }
                }
            }
            self.frn_store.remove_matching_idx_all(idx);
        }
        self.maybe_compact();
    }

    fn node_has_ancestor(&self, idx: u32, ancestor: u32) -> bool {
        let mut cur = idx;
        let mut steps = 0usize;
        while cur != NO_PARENT && steps < 96 {
            if cur == ancestor {
                return true;
            }
            let Some(node) = self.nodes.get(cur as usize) else {
                break;
            };
            cur = node.parent;
            steps += 1;
        }
        false
    }

    fn maybe_compact(&mut self) {
        let total = self.nodes.len();
        let dead = total.saturating_sub(self.alive_count);
        if dead > 10_000 && dead.saturating_mul(4) > total {
            self.compact();
        }
    }

    fn intern_name(&mut self, name: &str, is_dir: bool) -> (u32, u16, u16, bool) {
        let capped = truncate_utf8(name, MAX_NAME_LEN);
        let bytes = capped.as_bytes();
        let name_len = bytes.len() as u16;
        let non_ascii = !capped.is_ascii();
        let ext_hash = if is_dir { 0 } else { hash_ext_raw(capped) };
        if let Some(table) = self.names_intern.as_mut() {
            let slot = (intern_hash(bytes) as usize) & (NAMES_INTERN_SLOTS - 1);
            let (off, len) = table[slot];
            let start = off as usize;
            let end = start.saturating_add(len as usize);
            if usize::from(len) == bytes.len() && self.names.get(start..end) == Some(bytes) {
                return (off, len, ext_hash, non_ascii);
            }
            let name_off = self.names.len() as u32;
            self.names.extend_from_slice(bytes);
            table[slot] = (name_off, name_len);
            return (name_off, name_len, ext_hash, non_ascii);
        }
        let name_off = self.names.len() as u32;
        self.names.extend_from_slice(bytes);
        (name_off, name_len, ext_hash, non_ascii)
    }

    #[inline]
    fn node_name(&self, node: FileNode) -> &str {
        let start = node.name_off as usize;
        let end = start.saturating_add(node.name_len() as usize);
        let bytes = self.names.get(start..end).unwrap_or(&[]);
        // SAFETY: every name inserted through `intern_name` is a UTF-8 `&str`
        // (truncated on a char boundary), and `load_snapshot` validates every
        // node slice with `str::from_utf8` before constructing the arena.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }
}

fn canonicalize_path(path: &str) -> String {
    let replaced = path.replace('/', "\\");
    let trimmed = replaced.trim_end_matches('\\');
    if is_drive_prefix(trimmed) {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

fn is_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn validate_parent_graph(nodes: &[FileNode]) -> Result<()> {
    // Parent bounds were checked while reading each record. Mark each chain
    // twice at most, including forward links from directories moved after scan.
    #[derive(Clone, Copy, PartialEq)]
    enum Visit {
        New,
        Visiting,
        Done,
    }
    let mut state = vec![Visit::New; nodes.len()];
    for start in 0..nodes.len() {
        let mut idx = start as u32;
        while idx != NO_PARENT {
            match state[idx as usize] {
                Visit::Done => break,
                Visit::Visiting => bail!("cycle in snapshot parent graph at {idx}"),
                Visit::New => state[idx as usize] = Visit::Visiting,
            }
            idx = nodes[idx as usize].parent;
        }
        idx = start as u32;
        while idx != NO_PARENT && state[idx as usize] == Visit::Visiting {
            state[idx as usize] = Visit::Done;
            idx = nodes[idx as usize].parent;
        }
    }
    Ok(())
}

fn snapshot_temp_path(path: &Path) -> PathBuf {
    let sequence = SNAPSHOT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "snapshot.bin".into());
    path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        sequence
    ))
}

#[cfg(windows)]
fn replace_file_atomic(src: &Path, dst: &Path) -> Result<()> {
    let src_wide: Vec<u16> = src
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_wide: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Both paths are valid NUL-terminated UTF-16 buffers for the duration of the call.
    unsafe {
        MoveFileExW(
            PCWSTR(src_wide.as_ptr()),
            PCWSTR(dst_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .with_context(|| format!("replace snapshot {}", dst.display()))
}

#[cfg(not(windows))]
fn replace_file_atomic(src: &Path, dst: &Path) -> Result<()> {
    std::fs::rename(src, dst).with_context(|| format!("replace snapshot {}", dst.display()))
}

pub fn hash_path_lower(path: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for ch in path.chars() {
        let ch = if ch == '/' { '\\' } else { ch };
        for lc in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            for &b in lc.encode_utf8(&mut buf).as_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x100000001b3);
            }
        }
    }
    h
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn cap_utf8_bytes(bytes: &[u8], max_bytes: usize) -> usize {
    if bytes.len() <= max_bytes {
        return bytes.len();
    }
    let mut end = max_bytes;
    while end > 0 && (bytes[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    end
}

#[inline]
fn intern_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_i64(r: &mut impl Read) -> Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(i64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_search_mutations_and_snapshot_roundtrip() {
        let mut arena = FileArena::new();
        let root = arena.add_root(r"D:\", 0, Some(5));
        let proj = arena.add_child(root, "wincast", true, 0, Some(10), true);
        let src = arena.add_child(proj, "src", true, 0, Some(11), true);
        let _main = arena.add_child(src, "main.rs", false, 0, Some(12), true);
        let _cargo = arena.add_child(proj, "Cargo.toml", false, 0, Some(13), true);
        arena.cursors.push(VolumeCursor {
            volume_id: 0,
            drive_letter: b'D',
            journal_id: 99,
            next_usn: 1234,
        });

        let hits = arena.search(r"ext:rs src\main", 10, || false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, r"D:\wincast\src\main.rs");

        // Live path upsert & rename
        arena.upsert_by_path(r"D:\wincast\README.md", false, 0);
        arena.rename_by_path(r"D:\wincast\README.md", r"D:\wincast\GUIDE.md", false, 0);
        assert!(arena.search("readme", 10, || false).is_empty());
        let guide = arena.search("guide.md", 10, || false);
        assert_eq!(guide.len(), 1);
        assert_eq!(guide[0].path, r"D:\wincast\GUIDE.md");

        // Fuzzy fallback
        let fuzzy = arena.search("crgtl", 10, || false);
        assert!(fuzzy.iter().any(|h| h.name == "Cargo.toml"));

        // Snapshot round-trip
        let tmp = std::env::temp_dir().join(format!("wincast_arena_{}.bin", std::process::id()));
        arena.save_snapshot(&tmp).unwrap();
        let loaded = FileArena::load_snapshot(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(loaded.alive_count(), arena.alive_count());
        assert_eq!(loaded.cursors, arena.cursors);
        let after = loaded.search("ext:toml cargo", 10, || false);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].path, r"D:\wincast\Cargo.toml");
    }

    #[test]
    fn arena_respects_cancellation_and_frn_mutations() {
        let mut arena = FileArena::new();
        let _root = arena.add_root(r"C:\", 0, Some(5));
        arena.upsert_by_frn(0, 100, 5, "notes.txt", false);
        assert_eq!(arena.search("notes", 10, || false).len(), 1);
        assert!(arena.search("notes", 10, || true).is_empty());

        arena.upsert_by_frn(0, 100, 5, "journal.txt", false);
        assert!(arena.search("notes", 10, || false).is_empty());
        assert_eq!(
            arena.search("journal", 10, || false)[0].path,
            r"C:\journal.txt"
        );

        assert!(arena.remove_by_frn(0, 100));
        assert!(arena.search("journal", 10, || false).is_empty());
    }

    #[test]
    fn ntfs_finalize_keeps_path_index_empty_and_uses_directory_frn_lookups() {
        let mut arena = FileArena::new();
        let root = arena.add_root(r"C:\", 0, Some(5));
        let dev = arena.add_ntfs_node(root, "Dev", true, 1, 0, 10);
        let _file = arena.add_ntfs_node(dev, "Hello.RS", false, 2, 0, 11);
        let _uni = arena.add_ntfs_node(dev, "Café.txt", false, 2, 0, 12);
        arena.finalize_ntfs();

        assert!(arena.path_index.is_empty());
        assert!(arena.contains_frn(0, 10));
        assert!(!arena.contains_frn(0, 11));
        assert_eq!(
            arena.search("ext:rs hello", 10, || false)[0].path,
            r"C:\Dev\Hello.RS"
        );
        assert_eq!(
            arena.search("café", 10, || false)[0].path,
            r"C:\Dev\Café.txt"
        );
        assert!(arena.remove_by_parent_frn_and_name(0, 10, "Hello.RS"));
        assert!(arena.search("hello", 10, || false).is_empty());
        assert!(!arena.remove_by_parent_frn_and_name(0, 10, "Hello.RS"));
    }

    #[test]
    fn file_node_is_twelve_bytes_and_packs_fields() {
        assert_eq!(std::mem::size_of::<FileNode>(), 12);
        let node = FileNode::new(
            7,
            1234,
            1023,
            4095,
            FLAG_IS_DIR | FLAG_ALIVE | FLAG_NON_ASCII,
            200,
        );
        assert_eq!(node.parent, 7);
        assert_eq!(node.name_off, 1234);
        assert_eq!(node.name_len(), 1023);
        assert_eq!(node.ext_hash(), 4095);
        assert_eq!(node.depth(), 63);
        assert!(node.is_dir());
        assert!(node.is_alive());
        assert!(!node.is_ascii());
        assert_eq!(node.meta >> 31, 0);
    }

    #[test]
    fn bulk_load_interns_repeated_names() {
        let mut arena = FileArena::new();
        let root = arena.add_root(r"C:\", 0, Some(5));
        arena.begin_ntfs_bulk_load();
        assert!(arena.names_intern.is_some());
        let dir_a = arena.add_ntfs_node(root, "DirA", true, 1, 0, 10);
        let dir_b = arena.add_ntfs_node(root, "DirB", true, 1, 0, 11);
        let f1 = arena.add_ntfs_node(dir_a, "shared_name.txt", false, 2, 0, 100);
        let f2 = arena.add_ntfs_node(dir_b, "shared_name.txt", false, 2, 0, 101);
        let f3 = arena.add_ntfs_node(dir_a, "unique.txt", false, 2, 0, 102);

        assert_eq!(
            arena.nodes[f1 as usize].name_off,
            arena.nodes[f2 as usize].name_off
        );
        assert_eq!(
            arena.nodes[f1 as usize].name_len(),
            arena.nodes[f2 as usize].name_len()
        );
        assert_ne!(
            arena.nodes[f1 as usize].name_off,
            arena.nodes[f3 as usize].name_off
        );
        let shared = b"shared_name.txt";
        let occurrences = arena
            .names
            .windows(shared.len())
            .filter(|window| *window == shared)
            .count();
        assert_eq!(occurrences, 1);

        arena.finalize_ntfs();
        assert!(arena.names_intern.is_none());
        assert_eq!(arena.search("shared_name", 10, || false).len(), 2);
    }

    #[test]
    fn directory_only_frn_store_and_file_mutations() {
        let mut arena = FileArena::new();
        let root = arena.add_root(r"C:\", 0, Some(5));
        arena.begin_ntfs_bulk_load();
        let dir_a = arena.add_ntfs_node(root, "DirA", true, 1, 0, 10);
        let _dir_b = arena.add_ntfs_node(root, "DirB", true, 1, 0, 11);
        let _file = arena.add_ntfs_node(dir_a, "old.txt", false, 2, 0, 100);
        arena.finalize_ntfs();

        assert!(arena.contains_frn(0, 10));
        assert!(arena.contains_frn(0, 11));
        assert!(!arena.contains_frn(0, 100));

        assert!(arena.rename_file_by_parent_frn(0, 10, "old.txt", 10, "new.txt"));
        assert!(arena.search("old.txt", 10, || false).is_empty());
        assert_eq!(
            arena.search("new.txt", 10, || false)[0].path,
            r"C:\DirA\new.txt"
        );

        assert!(arena.rename_file_by_parent_frn(0, 10, "new.txt", 11, "moved.txt"));
        assert_eq!(
            arena.search("moved.txt", 10, || false)[0].path,
            r"C:\DirB\moved.txt"
        );

        assert!(arena.rename_file_by_parent_frn(0, 10, "missing.txt", 11, "upserted.txt"));
        assert_eq!(
            arena.search("upserted.txt", 10, || false)[0].path,
            r"C:\DirB\upserted.txt"
        );

        assert!(arena.remove_by_parent_frn_and_name(0, 11, "Moved.TXT"));
        assert!(arena.search("moved.txt", 10, || false).is_empty());
        assert!(!arena.remove_by_parent_frn_and_name(0, 11, "moved.txt"));

        assert!(!arena.rename_file_by_parent_frn(0, 10, "missing2.txt", 999, "x.txt"));

        let _gone = arena.add_ntfs_node(dir_a, "gone.txt", false, 2, 0, 200);
        assert!(arena.rename_file_by_parent_frn(0, 10, "gone.txt", 999, "x.txt"));
        assert!(arena.search("gone.txt", 10, || false).is_empty());
    }

    #[test]
    fn path_filter_matches_directory_and_cross_boundary() {
        let mut arena = FileArena::new();
        let root = arena.add_root(r"D:\", 0, Some(5));
        let wincast = arena.add_child(root, "wincast", true, 0, Some(10), true);
        let src = arena.add_child(wincast, "src", true, 0, Some(11), true);
        let _main = arena.add_child(src, "main.rs", false, 0, Some(12), true);
        let _lib = arena.add_child(src, "lib.rs", false, 0, Some(13), true);
        let other = arena.add_child(wincast, "other", true, 0, Some(14), true);
        let _main_other = arena.add_child(other, "main.rs", false, 0, Some(15), true);

        let by_dir = arena.search("path:src", 10, || false);
        assert!(
            by_dir
                .iter()
                .any(|hit| hit.path == r"D:\wincast\src\main.rs")
        );
        assert!(
            by_dir
                .iter()
                .any(|hit| hit.path == r"D:\wincast\src\lib.rs")
        );
        assert!(
            !by_dir
                .iter()
                .any(|hit| hit.path == r"D:\wincast\other\main.rs")
        );

        let cross = arena.search(r"path:src\main", 10, || false);
        assert_eq!(cross.len(), 1);
        assert_eq!(cross[0].path, r"D:\wincast\src\main.rs");

        let combined = arena.search(r"ext:rs src\main", 10, || false);
        assert_eq!(combined.len(), 1);
        assert_eq!(combined[0].path, r"D:\wincast\src\main.rs");

        let negated = arena.search("ext:rs !path:src", 10, || false);
        assert!(
            negated
                .iter()
                .any(|hit| hit.path == r"D:\wincast\other\main.rs")
        );
        assert!(
            !negated
                .iter()
                .any(|hit| hit.path == r"D:\wincast\src\main.rs")
        );
    }

    #[test]
    fn load_snapshot_recomputes_twelve_bit_ext_hash() {
        let tmp = std::env::temp_dir().join(format!(
            "wincast_arena_v1_compat_{}.bin",
            std::process::id()
        ));
        let names = b"C:\\test.rs";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SNAPSHOT_MAGIC);
        bytes.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(names.len() as u64).to_le_bytes());
        // Root directory record: old 16-bit ext_hash is intentionally arbitrary.
        bytes.extend_from_slice(&NO_PARENT.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&3u16.to_le_bytes());
        bytes.extend_from_slice(&0x1234u16.to_le_bytes());
        bytes.extend_from_slice(&[FLAG_IS_DIR | FLAG_ALIVE, 0, 0]);
        // File record with old 16-bit ext_hash that does not match the new fold.
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&7u16.to_le_bytes());
        bytes.extend_from_slice(&0xABCDu16.to_le_bytes());
        bytes.extend_from_slice(&[FLAG_ALIVE, 1, 0]);
        bytes.extend_from_slice(names);
        std::fs::write(&tmp, &bytes).unwrap();

        let loaded = FileArena::load_snapshot(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        let hits = loaded.search("ext:rs test", 10, || false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, r"C:\test.rs");
    }

    #[test]
    fn snapshot_v1_golden_bytes_and_interned_names() {
        let mut arena = FileArena::new();
        let root = arena.add_root(r"C:\", 0, Some(5));
        arena.begin_ntfs_bulk_load();
        let a = arena.add_ntfs_node(root, "A", true, 1, 0, 6);
        let dead = arena.add_ntfs_node(root, "gone", false, 1, 0, 7);
        let b = arena.add_ntfs_node(root, "B", true, 1, 0, 8);
        let first = arena.add_ntfs_node(a, "x", false, 2, 0, 9);
        let second = arena.add_ntfs_node(b, "x", false, 2, 0, 10);
        assert_eq!(
            arena.nodes[first as usize].name_off,
            arena.nodes[second as usize].name_off
        );
        arena.mark_dead(dead);
        arena.cursors.push(VolumeCursor {
            volume_id: 2,
            drive_letter: b'C',
            journal_id: 0x0102,
            next_usn: -2,
        });
        let path = snapshot_temp_path(&std::env::temp_dir().join("golden.bin"));
        arena.save_snapshot(&path).unwrap();
        let expected = b"TCFX\x01\0\0\0\x01\0\0\0\x03\0\0\0C:\\\
            \x01\0\0\0\x02C\x02\x01\0\0\0\0\0\0\xfe\xff\xff\xff\xff\xff\xff\xff\
            \x05\0\0\0\x07\0\0\0\0\0\0\0\
            \xff\xff\xff\xff\0\0\0\0\x03\0\0\0\x03\0\0\
            \0\0\0\0\x03\0\0\0\x01\0\0\0\x03\x01\0\
            \0\0\0\0\x04\0\0\0\x01\0\0\0\x03\x01\0\
            \x01\0\0\0\x05\0\0\0\x01\0\0\0\x02\x02\0\
            \x02\0\0\0\x06\0\0\0\x01\0\0\0\x02\x02\0C:\\ABxx";
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        let loaded = FileArena::load_snapshot(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(loaded.reconstruct_path(3), r"C:\A\x");
        assert_eq!(loaded.reconstruct_path(4), r"C:\B\x");
    }

    #[test]
    fn optimized_search_matches_reference() {
        let mut arena = FileArena::new();
        let root = arena.add_root(r"C:\", 0, None);
        let dir = arena.add_child(root, "Docs", true, 0, None, false);
        let collision = (0..100_000)
            .map(|n| format!("alpha.x{n}"))
            .find(|name| hash_ext_raw(name) == hash_ext_raw("alpha.rs"))
            .unwrap();
        for name in [
            "Alpha.RS",
            "pre-alpha.txt",
            "alphabet.rs",
            "ALPHA-old.rs",
            "CAFÉ.rs",
            "café.TXT",
            &collision,
        ] {
            arena.add_child(dir, name, false, 0, None, false);
        }
        for size in [
            PARALLEL_SEARCH_THRESHOLD - 1,
            PARALLEL_SEARCH_THRESHOLD,
            PARALLEL_SEARCH_THRESHOLD + 1,
        ] {
            while arena.nodes.len() + 1 < size {
                arena.add_child(root, "noise", false, 0, None, false);
            }
            arena.add_child(root, &format!("alpha-{size}.rs"), false, 0, None, false);
            for query in [
                "alpha",
                "CAFÉ",
                "alpha !old",
                "file:al?h*.rs",
                "ext:rs alpha",
                r"path:docs alpha",
                "folder:Docs",
            ] {
                let parsed = ParsedQuery::parse(query);
                let mut reference = Vec::new();
                for (id, &node) in arena.nodes.iter().enumerate() {
                    let lower = arena.node_name(node).to_lowercase();
                    if node.is_alive()
                        && parsed.matches_name_fast(&lower, node.ext_hash(), node.is_dir())
                        && (!parsed.needs_path
                            || parsed
                                .matches_path(&arena.reconstruct_path(id as u32).to_lowercase()))
                    {
                        reference.push((
                            id,
                            parsed.score_candidate(&lower, node.is_dir(), node.depth()),
                        ));
                    }
                }
                reference.sort_by_key(|&(id, score)| (Reverse(score), id));
                assert!(!reference.is_empty(), "{query}");
                let actual: Vec<_> = arena
                    .search(query, 32, || false)
                    .into_iter()
                    .map(|hit| {
                        let id = reference
                            .iter()
                            .find(|&&(id, _)| arena.reconstruct_path(id as u32) == hit.path)
                            .unwrap()
                            .0;
                        (id, hit.score)
                    })
                    .collect();
                assert_eq!(actual, reference, "{query} at {size}");
            }
        }
    }

    #[test]
    fn snapshot_rejects_invalid_parent_graph() {
        let path = snapshot_temp_path(&std::env::temp_dir().join("parents.bin"));
        let mut arena = FileArena::new();
        let root = arena.add_root(r"C:\", 0, None);
        let a = arena.add_child(root, "a", true, 0, None, false);
        let b = arena.add_child(a, "b", true, 0, None, false);
        arena.nodes[a as usize].parent = b;
        arena.save_snapshot(&path).unwrap();
        assert!(FileArena::load_snapshot(&path).is_err());
        arena.nodes[b as usize].parent = root;
        arena.save_snapshot(&path).unwrap();
        assert_eq!(
            FileArena::load_snapshot(&path).unwrap().reconstruct_path(a),
            r"C:\b\a"
        );
        arena.nodes[b as usize].name_off = u32::MAX;
        arena.save_snapshot(&path).unwrap();
        assert!(FileArena::load_snapshot(&path).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn snapshot_loads_shared_name_offsets_without_compaction() {
        let path = snapshot_temp_path(&std::env::temp_dir().join("intern.bin"));
        let mut arena = FileArena::new();
        let root = arena.add_root(r"C:\", 0, Some(5));
        arena.begin_ntfs_bulk_load();
        for (i, dir) in ["a", "b"].into_iter().enumerate() {
            let parent = arena.add_ntfs_node(root, dir, true, 1, 0, 6 + i as u64);
            arena.add_ntfs_node(parent, "same.txt", false, 2, 0, 10 + i as u64);
        }
        arena.finalize_ntfs();
        arena.save_snapshot(&path).unwrap();
        let loaded = FileArena::load_snapshot(&path).unwrap();
        assert_eq!(loaded.nodes[2].name_off, loaded.nodes[4].name_off);
        assert_eq!(loaded.reconstruct_path(4), r"C:\b\same.txt");
        std::fs::remove_file(path).unwrap();
    }
}
