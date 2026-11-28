use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::indexer::query::{ParsedQuery, extract_ext_lower, hash_ext};

const SNAPSHOT_MAGIC: &[u8; 4] = b"TCFX";
const SNAPSHOT_VERSION: u32 = 1;
pub const NO_PARENT: u32 = u32::MAX;
const FLAG_IS_DIR: u8 = 1 << 0;
const FLAG_ALIVE: u8 = 1 << 1;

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
    name_len: u16,
    lower_off: u32,
    lower_len: u16,
    ext_hash: u16,
    flags: u8,
    depth: u8,
    volume_id: u8,
}

impl FileNode {
    #[inline]
    fn is_dir(self) -> bool {
        (self.flags & FLAG_IS_DIR) != 0
    }

    #[inline]
    fn is_alive(self) -> bool {
        (self.flags & FLAG_ALIVE) != 0
    }
}

pub struct FileArena {
    nodes: Vec<FileNode>,
    names: Vec<u8>,
    lower_names: Vec<u8>,
    alive_count: usize,
    frn_index: HashMap<(u8, u64), u32>,
    path_index: HashMap<u64, u32>,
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
            lower_names: Vec::new(),
            alive_count: 0,
            frn_index: HashMap::new(),
            path_index: HashMap::new(),
            cursors: Vec::new(),
            roots: Vec::new(),
        }
    }

    pub fn with_capacity(est_nodes: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(est_nodes),
            names: Vec::with_capacity(est_nodes.saturating_mul(24)),
            lower_names: Vec::with_capacity(est_nodes.saturating_mul(24)),
            alive_count: 0,
            frn_index: HashMap::new(),
            path_index: HashMap::new(),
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

    pub fn add_root(&mut self, root_path: &str, volume_id: u8, frn: Option<u64>) -> u32 {
        let trimmed = root_path.trim_end_matches('\\');
        let stored = if trimmed.len() == 2 && trimmed.ends_with(':') {
            format!("{trimmed}\\")
        } else {
            trimmed.to_string()
        };
        if !self.roots.contains(&stored) {
            self.roots.push(stored.clone());
        }
        let idx = self.push_node(NO_PARENT, &stored, true, 0, volume_id);
        if let Some(f) = frn {
            self.frn_index.insert((volume_id, f), idx);
        }
        self.path_index.insert(hash_path_lower(&stored), idx);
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
            .map(|n| n.depth.saturating_add(1))
            .unwrap_or(1);
        let idx = self.push_node(parent, name, is_dir, depth, volume_id);
        if let Some(f) = frn {
            self.frn_index.insert((volume_id, f), idx);
        }
        if track_path {
            let full = self.reconstruct_path(idx);
            self.path_index.insert(hash_path_lower(&full), idx);
        }
        idx
    }

    pub fn upsert_by_frn(
        &mut self,
        volume_id: u8,
        frn: u64,
        parent_frn: u64,
        name: &str,
        is_dir: bool,
    ) -> u32 {
        let parent_idx = self.frn_index.get(&(volume_id, parent_frn)).copied().unwrap_or(NO_PARENT);
        if let Some(&existing) = self.frn_index.get(&(volume_id, frn)) {
            self.update_node_name_and_parent(existing, parent_idx, name, is_dir);
            return existing;
        }
        let depth = if parent_idx == NO_PARENT {
            1
        } else {
            self.nodes.get(parent_idx as usize).map(|n| n.depth.saturating_add(1)).unwrap_or(1)
        };
        let idx = self.push_node(parent_idx, name, is_dir, depth, volume_id);
        self.frn_index.insert((volume_id, frn), idx);
        idx
    }

    pub fn remove_by_frn(&mut self, volume_id: u8, frn: u64) -> bool {
        if let Some(idx) = self.frn_index.remove(&(volume_id, frn)) {
            self.mark_dead(idx);
            return true;
        }
        false
    }

    pub fn resolve_unlinked_frns(&mut self, pending: &[(u8, u64, u64)]) {
        for &(vol, frn, parent_frn) in pending {
            if let (Some(&idx), Some(&p_idx)) =
                (self.frn_index.get(&(vol, frn)), self.frn_index.get(&(vol, parent_frn)))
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
            self.nodes[i].depth = depth;
        }
    }

    pub fn upsert_by_path(&mut self, full_path: &str, is_dir: bool, volume_id: u8) -> Option<u32> {
        let normalized = full_path.trim_end_matches('\\');
        if normalized.is_empty() {
            return None;
        }
        let h = hash_path_lower(normalized);
        if let Some(&idx) = self.path_index.get(&h) {
            if let Some(node) = self.nodes.get_mut(idx as usize) {
                if !node.is_alive() {
                    node.flags |= FLAG_ALIVE;
                    self.alive_count += 1;
                }
                if is_dir {
                    node.flags |= FLAG_IS_DIR;
                } else {
                    node.flags &= !FLAG_IS_DIR;
                }
            }
            return Some(idx);
        }
        let (parent_str, name) = normalized.rsplit_once('\\')?;
        if name.is_empty() {
            return None;
        }
        let parent_key = if parent_str.len() == 2 && parent_str.ends_with(':') {
            format!("{parent_str}\\")
        } else {
            parent_str.to_string()
        };
        let parent_idx = match self.path_index.get(&hash_path_lower(&parent_key)).copied() {
            Some(p) => p,
            None => self.upsert_by_path(&parent_key, true, volume_id)?,
        };
        let idx = self.add_child(parent_idx, name, is_dir, volume_id, None, false);
        self.path_index.insert(h, idx);
        Some(idx)
    }

    pub fn remove_by_path(&mut self, full_path: &str) -> bool {
        let normalized = full_path.trim_end_matches('\\');
        let h = hash_path_lower(normalized);
        if let Some(idx) = self.path_index.remove(&h) {
            self.mark_dead(idx);
            return true;
        }
        false
    }

    pub fn rename_by_path(&mut self, old_path: &str, new_path: &str, is_dir: bool, volume_id: u8) {
        let old_norm = old_path.trim_end_matches('\\');
        let new_norm = new_path.trim_end_matches('\\');
        let old_h = hash_path_lower(old_norm);
        let new_h = hash_path_lower(new_norm);
        if let Some(idx) = self.path_index.remove(&old_h) {
            if let Some((parent_str, new_name)) = new_norm.rsplit_once('\\') {
                let parent_key = if parent_str.len() == 2 && parent_str.ends_with(':') {
                    format!("{parent_str}\\")
                } else {
                    parent_str.to_string()
                };
                if let Some(&p_idx) = self.path_index.get(&hash_path_lower(&parent_key)) {
                    self.update_node_name_and_parent(idx, p_idx, new_name, is_dir);
                    self.path_index.insert(new_h, idx);
                    if is_dir {
                        self.rebuild_path_index();
                    }
                    return;
                }
            }
            self.mark_dead(idx);
        }
        let _ = self.upsert_by_path(new_norm, is_dir, volume_id);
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

        let cap = limit.saturating_mul(4).max(128);
        let mut candidates: Vec<(i64, u32)> = Vec::with_capacity(cap.min(256));
        let mut min_score = i64::MIN;

        for (idx, node) in self.nodes.iter().enumerate() {
            if (idx & 0xFFF) == 0 && is_cancelled() {
                return Vec::new();
            }
            if !node.is_alive() {
                continue;
            }
            let lower_name = self.node_lower_name(*node);
            if !parsed.matches_name_fast(lower_name, node.ext_hash, node.is_dir()) {
                continue;
            }
            if parsed.needs_path {
                let path = self.reconstruct_path(idx as u32);
                if !parsed.matches_path(&path.to_lowercase()) {
                    continue;
                }
            }
            let score = parsed.score_candidate(lower_name, node.is_dir(), node.depth);
            if candidates.len() < cap {
                candidates.push((score, idx as u32));
                if candidates.len() == cap {
                    min_score = candidates.iter().map(|(s, _)| *s).min().unwrap_or(i64::MIN);
                }
            } else if score > min_score
                && let Some(pos) = candidates.iter().position(|(s, _)| *s == min_score)
            {
                candidates[pos] = (score, idx as u32);
                min_score = candidates.iter().map(|(s, _)| *s).min().unwrap_or(i64::MIN);
            }
        }

        if candidates.is_empty() && parsed.has_positive_name_terms() && !parsed.needs_path && !is_cancelled() {
            self.fuzzy_fallback_search(&parsed, limit, &is_cancelled, &mut candidates);
        }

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
                Some(FileHit { name, path, is_dir: node.is_dir(), score })
            })
            .collect()
    }

    fn fuzzy_fallback_search<F>(
        &self,
        parsed: &ParsedQuery,
        limit: usize,
        is_cancelled: &F,
        out: &mut Vec<(i64, u32)>,
    ) where
        F: Fn() -> bool,
    {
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
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut utf32_buf = Vec::new();
        let cap = limit.saturating_mul(2).max(64);

        for (idx, node) in self.nodes.iter().enumerate() {
            if (idx & 0x7FF) == 0 && is_cancelled() {
                out.clear();
                return;
            }
            if !node.is_alive() {
                continue;
            }
            match parsed.kind {
                crate::indexer::query::KindFilter::FilesOnly if node.is_dir() => continue,
                crate::indexer::query::KindFilter::FoldersOnly if !node.is_dir() => continue,
                _ => {}
            }
            if !parsed.extensions.is_empty()
                && (node.is_dir() || !parsed.extensions.iter().any(|(h, _)| *h == node.ext_hash))
            {
                continue;
            }
            let lower_name = self.node_lower_name(*node);
            if let Some(s) = pattern.score(Utf32Str::new(lower_name, &mut utf32_buf), &mut matcher) {
                let score = i64::from(s) * 10 - i64::from(node.depth) * 100;
                if out.len() < cap {
                    out.push((score, idx as u32));
                } else if let Some((pos, min_s)) =
                    out.iter().enumerate().min_by_key(|(_, (sc, _))| *sc).map(|(p, (sc, _))| (p, *sc))
                    && score > min_s
                {
                    out[pos] = (score, idx as u32);
                }
            }
        }
    }

    pub fn reconstruct_path(&self, idx: u32) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(12);
        let mut cur = idx;
        let mut steps = 0;
        while cur != NO_PARENT && steps < 96 {
            let Some(node) = self.nodes.get(cur as usize) else {
                break;
            };
            parts.push(self.node_name(*node));
            cur = node.parent;
            steps += 1;
        }
        if parts.is_empty() {
            return String::new();
        }
        parts.reverse();
        let total_len: usize = parts.iter().map(|p| p.len() + 1).sum();
        let mut out = String::with_capacity(total_len);
        for (i, part) in parts.into_iter().enumerate() {
            if i > 0 && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(part);
        }
        out
    }

    pub fn save_snapshot(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        let tmp = path.with_extension("bin.tmp");
        {
            let file = File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
            let mut w = BufWriter::new(file);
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
            w.write_all(&(self.nodes.len() as u32).to_le_bytes())?;
            w.write_all(&(self.names.len() as u64).to_le_bytes())?;
            for n in &self.nodes {
                w.write_all(&n.parent.to_le_bytes())?;
                w.write_all(&n.name_off.to_le_bytes())?;
                w.write_all(&n.name_len.to_le_bytes())?;
                w.write_all(&n.ext_hash.to_le_bytes())?;
                w.write_all(&[n.flags, n.depth, n.volume_id])?;
            }
            w.write_all(&self.names)?;
            w.flush()?;
        }
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path).with_context(|| format!("rename snapshot to {}", path.display()))?;
        Ok(())
    }

    pub fn load_snapshot(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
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
        let names_len = read_u64(&mut r)? as usize;
        if node_count > 20_000_000 || names_len > 1_024 * 1_024 * 1_024 {
            bail!("snapshot exceeds safety bounds");
        }

        let mut raw_nodes = Vec::with_capacity(node_count);
        let mut alive_count = 0usize;
        for _ in 0..node_count {
            let mut rec = [0u8; 15];
            r.read_exact(&mut rec)?;
            let parent = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
            let name_off = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
            let name_len = u16::from_le_bytes([rec[8], rec[9]]);
            let ext_hash = u16::from_le_bytes([rec[10], rec[11]]);
            let flags = rec[12];
            let depth = rec[13];
            let volume_id = rec[14];
            if (flags & FLAG_ALIVE) != 0 {
                alive_count += 1;
            }
            raw_nodes.push(FileNode {
                parent,
                name_off,
                name_len,
                lower_off: 0,
                lower_len: 0,
                ext_hash,
                flags,
                depth,
                volume_id,
            });
        }

        let mut names = vec![0u8; names_len];
        r.read_exact(&mut names)?;

        let mut lower_names = Vec::with_capacity(names_len);
        for node in &mut raw_nodes {
            let start = node.name_off as usize;
            let end = start.saturating_add(node.name_len as usize);
            if end > names.len() {
                bail!("corrupt node name slice");
            }
            let slice = std::str::from_utf8(&names[start..end])?;
            let lo_off = lower_names.len() as u32;
            if slice.is_ascii() {
                for &b in slice.as_bytes() {
                    lower_names.push(b.to_ascii_lowercase());
                }
            } else {
                let lowered = slice.to_lowercase();
                lower_names.extend_from_slice(lowered.as_bytes());
            }
            let lo_len = (lower_names.len() as u32 - lo_off).min(u16::MAX as u32) as u16;
            node.lower_off = lo_off;
            node.lower_len = lo_len;
        }

        Ok(Self {
            nodes: raw_nodes,
            names,
            lower_names,
            alive_count,
            frn_index: HashMap::new(),
            path_index: HashMap::new(),
            cursors,
            roots,
        })
    }

    fn push_node(&mut self, parent: u32, name: &str, is_dir: bool, depth: u8, volume_id: u8) -> u32 {
        let (name_off, name_len, lower_off, lower_len, ext_hash) = self.intern_name(name, is_dir);
        let flags = FLAG_ALIVE | if is_dir { FLAG_IS_DIR } else { 0 };
        let idx = self.nodes.len() as u32;
        self.nodes.push(FileNode {
            parent,
            name_off,
            name_len,
            lower_off,
            lower_len,
            ext_hash,
            flags,
            depth,
            volume_id,
        });
        self.alive_count += 1;
        idx
    }

    fn update_node_name_and_parent(&mut self, idx: u32, parent: u32, name: &str, is_dir: bool) {
        let (name_off, name_len, lower_off, lower_len, ext_hash) = self.intern_name(name, is_dir);
        let depth = if parent == NO_PARENT {
            1
        } else {
            self.nodes.get(parent as usize).map(|n| n.depth.saturating_add(1)).unwrap_or(1)
        };
        if let Some(node) = self.nodes.get_mut(idx as usize) {
            if !node.is_alive() {
                self.alive_count += 1;
            }
            node.parent = parent;
            node.name_off = name_off;
            node.name_len = name_len;
            node.lower_off = lower_off;
            node.lower_len = lower_len;
            node.ext_hash = ext_hash;
            node.flags = FLAG_ALIVE | if is_dir { FLAG_IS_DIR } else { 0 };
            node.depth = depth;
        }
    }

    fn mark_dead(&mut self, idx: u32) {
        if let Some(node) = self.nodes.get_mut(idx as usize)
            && node.is_alive()
        {
            node.flags &= !FLAG_ALIVE;
            self.alive_count = self.alive_count.saturating_sub(1);
        }
    }

    fn intern_name(&mut self, name: &str, is_dir: bool) -> (u32, u16, u32, u16, u16) {
        let capped = truncate_utf8(name, u16::MAX as usize);
        let name_off = self.names.len() as u32;
        self.names.extend_from_slice(capped.as_bytes());
        let name_len = capped.len() as u16;

        let lower_off = self.lower_names.len() as u32;
        let ext_hash = if capped.is_ascii() {
            for &b in capped.as_bytes() {
                self.lower_names.push(b.to_ascii_lowercase());
            }
            if is_dir {
                0
            } else {
                let lower_slice =
                    std::str::from_utf8(&self.lower_names[lower_off as usize..]).unwrap_or("");
                hash_ext(extract_ext_lower(lower_slice))
            }
        } else {
            let lowered = capped.to_lowercase();
            let lo_capped = truncate_utf8(&lowered, u16::MAX as usize);
            self.lower_names.extend_from_slice(lo_capped.as_bytes());
            if is_dir { 0 } else { hash_ext(extract_ext_lower(lo_capped)) }
        };
        let lower_len = (self.lower_names.len() as u32 - lower_off) as u16;
        (name_off, name_len, lower_off, lower_len, ext_hash)
    }

    #[inline]
    fn node_name(&self, node: FileNode) -> &str {
        let start = node.name_off as usize;
        let end = start + node.name_len as usize;
        std::str::from_utf8(&self.names[start..end]).unwrap_or("")
    }

    #[inline]
    fn node_lower_name(&self, node: FileNode) -> &str {
        let start = node.lower_off as usize;
        let end = start + node.lower_len as usize;
        std::str::from_utf8(&self.lower_names[start..end]).unwrap_or("")
    }
}

pub fn hash_path_lower(path: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for ch in path.chars() {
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
        assert_eq!(arena.search("journal", 10, || false)[0].path, r"C:\journal.txt");

        assert!(arena.remove_by_frn(0, 100));
        assert!(arena.search("journal", 10, || false).is_empty());
    }
}
