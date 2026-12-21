use std::collections::HashMap;

mod compact;
mod frn;
mod mutation;
mod node;
mod path_filter;
mod search;
mod snapshot;
#[cfg(test)]
mod tests;

use frn::FrnStore;
use node::FileNode;

pub const NO_PARENT: u32 = u32::MAX;
const FLAG_IS_DIR: u8 = 1 << 0;
const FLAG_ALIVE: u8 = 1 << 1;
const FLAG_NON_ASCII: u8 = 1 << 2;
const MAX_NAME_LEN: usize = 1023;
const MAX_DEPTH: u8 = 63;
const NAMES_INTERN_SLOTS: usize = 65_536;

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

    pub(crate) fn ntfs_checkpoint(&self) -> (usize, usize, usize) {
        (self.nodes.len(), self.names.len(), self.alive_count)
    }

    pub(crate) fn rollback_ntfs_volume(
        &mut self,
        volume_id: u8,
        checkpoint: (usize, usize, usize),
    ) {
        let (nodes_len, names_len, alive_count) = checkpoint;
        self.nodes.truncate(nodes_len);
        self.names.truncate(names_len);
        self.alive_count = alive_count;
        if let Some(intern) = self.names_intern.as_deref_mut() {
            let cutoff = names_len as u32;
            for slot in intern.iter_mut() {
                if slot.0 >= cutoff {
                    *slot = (0, 0);
                }
            }
        }
        self.frn_store.clear_volume(volume_id);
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
