mod column;
mod compact;
mod frn;
mod mutation;
mod names;
mod node;
mod path_filter;
mod search;
mod snapshot;
#[cfg(test)]
mod tests;

use column::Column;
use frn::FrnStore;
use names::{Names, NewNames};
use node::{FileNode, MAX_NODES};
pub(crate) use snapshot::remove_unfinished;
use std::collections::HashMap;

pub const NO_PARENT: u32 = u32::MAX;
const MAX_NAME_LEN: usize = 1023;
/// Longest chain of folders that is followed, in case a corrupt file links them in a circle.
const MAX_CHAIN: usize = 96;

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

/// Every indexed file and folder.
///
/// Names are stored once and sorted, and the entries that share a name sit together. A search
/// therefore reads each name once, and an entry is found by its folder and name without an index.
/// The big lists can stay in the file they were saved to, where they take up no memory.
#[derive(Default)]
pub struct FileArena {
    nodes: Column<FileNode>,
    names: Names,
    /// Nodes `groups[n]..groups[n + 1]` carry sorted name `n`. Nodes and names beyond the
    /// groups were added later and are in no particular order.
    groups: Column<u32>,
    /// Grouped nodes that have another name now.
    renamed: Vec<u32>,
    /// Finds the nodes that no group describes, by a hash of their folder and name.
    loose: HashMap<u64, u32>,
    /// Folders that were removed or moved, which still has to be passed on to their contents.
    changed_dirs: Vec<u32>,
    /// Present while a whole disk loads, before anything is sorted.
    loading: Option<NewNames>,
    in_batch: bool,
    alive_count: usize,
    frn_store: FrnStore,
    pub cursors: Vec<VolumeCursor>,
    pub roots: Vec<String>,
    /// The drives that were there when the disks were read from end to end, also those that
    /// could not be read. And when that was, in seconds since 1970.
    pub(crate) drives: String,
    pub(crate) scanned_at: u64,
}

impl FileArena {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn alive_count(&self) -> usize {
        self.alive_count
    }

    /// Whether removed or unsorted entries are left to clean up.
    pub fn needs_compaction(&self) -> bool {
        self.nodes.len() > self.alive_count || self.loose_count() > 0
    }

    #[inline]
    pub(crate) fn get_frn(&self, volume_id: u8, frn: u64) -> Option<u32> {
        let idx = self.frn_store.get(volume_id, frn)?;
        self.nodes.get(idx as usize)?.is_alive().then_some(idx)
    }

    #[inline]
    pub(crate) fn contains_frn(&self, volume_id: u8, frn: u64) -> bool {
        self.get_frn(volume_id, frn).is_some()
    }

    #[inline]
    pub(crate) fn node_depth(&self, idx: u32) -> u8 {
        self.nodes.get(idx as usize).map_or(0, |node| node.depth())
    }

    pub fn reconstruct_path(&self, idx: u32) -> String {
        self.path_of(idx, |name, path| self.names.push_real(name, path))
    }

    fn lower_path(&self, idx: u32) -> String {
        self.path_of(idx, |name, path| path.push_str(self.names.lower(name)))
    }

    fn path_of(&self, idx: u32, push: impl Fn(u32, &mut String)) -> String {
        let chain: Vec<u32> = self.chain(idx).map(|(_, node)| node.name()).collect();
        let mut path = String::with_capacity(chain.len() * 16);
        for &name in chain.iter().rev() {
            if !path.is_empty() && !path.ends_with('\\') {
                path.push('\\');
            }
            push(name, &mut path);
        }
        path
    }

    /// A node and the folders above it, up to its root.
    fn chain(&self, idx: u32) -> impl Iterator<Item = (u32, FileNode)> + '_ {
        let node_at = |idx: u32| Some((idx, *self.nodes.get(idx as usize)?));
        std::iter::successors(node_at(idx), move |(_, node)| node_at(node.parent)).take(MAX_CHAIN)
    }

    #[inline]
    fn sorted_names(&self) -> u32 {
        self.groups.len().saturating_sub(1) as u32
    }

    #[inline]
    fn grouped_nodes(&self) -> u32 {
        self.groups.last().copied().unwrap_or(0)
    }

    /// The nodes that carry the sorted name `name`, except those added later.
    #[inline]
    fn group(&self, name: u32) -> impl Iterator<Item = u32> + '_ {
        let at = name as usize;
        (self.groups[at]..self.groups[at + 1])
            .filter(move |&idx| self.nodes[idx as usize].name() == name)
    }

    /// The nodes that no group describes.
    fn loose_nodes(&self) -> impl Iterator<Item = u32> + '_ {
        (self.grouped_nodes()..self.nodes.len() as u32).chain(self.renamed.iter().copied())
    }

    fn loose_count(&self) -> usize {
        self.nodes.len() - self.grouped_nodes() as usize + self.renamed.len()
    }
}
