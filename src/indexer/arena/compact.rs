use super::{FileArena, FileNode, MAX_NAME_LEN, NO_PARENT};
use std::collections::HashMap;

impl FileArena {
    pub(super) fn compacted_storage(&self) -> (Vec<FileNode>, Vec<u8>, Vec<u32>) {
        let old_len = self.nodes.len();
        let mut old_to_new = vec![NO_PARENT; old_len];
        let mut nodes = Vec::with_capacity(self.alive_count);
        let mut names_capacity = 0usize;
        for (old_idx, &node) in self.nodes.iter().enumerate() {
            if node.is_alive() {
                old_to_new[old_idx] = nodes.len() as u32;
                nodes.push(node);
                names_capacity += node.name_len() as usize;
            }
        }
        let mut names = Vec::with_capacity(names_capacity);
        for node in &mut nodes {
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
        }
        (nodes, names, old_to_new)
    }

    pub fn compact(&mut self) {
        self.names_intern = None;
        let had_path_index = !self.path_index.is_empty();
        let (nodes, names, old_to_new) = self.compacted_storage();
        self.nodes = nodes;
        self.names = names;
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
}
