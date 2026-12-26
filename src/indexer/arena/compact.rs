use super::names::{IN_USE, NewNames, UNUSED};
use super::{FileArena, FileNode, NO_PARENT};
use std::collections::HashMap;

impl FileArena {
    /// Starts loading a whole disk. Nothing can be looked up by name until `finish_loading`.
    pub fn begin_loading(&mut self) {
        let old = std::mem::take(&mut self.names);
        let mut names = NewNames::default();
        for at in 0..self.nodes.len() {
            let name = names.add(&old.real(self.nodes[at].name()));
            self.nodes.edit(at).set_name(name);
        }
        self.groups = Vec::new().into();
        self.renamed = Vec::new();
        self.loose = HashMap::new();
        self.loading = Some(names);
    }

    pub fn finish_loading(&mut self) {
        let Some(names) = self.loading.take() else {
            return;
        };
        self.update_contents();
        let mut new_ids = self.names_in_use(names.len());
        self.names = names.into_sorted(&mut new_ids);
        self.regroup(&new_ids);
    }

    /// Drops removed entries and sorts the rest by name.
    pub fn compact(&mut self) {
        self.update_contents();
        let mut new_ids = self.names_in_use(self.names.len());
        let names = self.names.sorted_again(self.sorted_names(), &mut new_ids);
        self.names = names;
        self.regroup(&new_ids);
    }

    fn names_in_use(&self, count: usize) -> Vec<u32> {
        let mut ids = vec![UNUSED; count];
        for node in self.nodes.iter().filter(|node| node.is_alive()) {
            ids[node.name() as usize] = IN_USE;
        }
        ids
    }

    /// Puts the entries in the order of their names, which are sorted already.
    fn regroup(&mut self, new_names: &[u32]) {
        let alive = |node: &FileNode| node.is_alive();
        let mut groups = vec![0u32; self.names.len() + 1];
        for node in self.nodes.iter().copied().filter(alive) {
            groups[new_names[node.name() as usize] as usize + 1] += 1;
        }
        for name in 1..groups.len() {
            groups[name] += groups[name - 1];
        }

        let mut next = groups.clone();
        let mut new_nodes = vec![NO_PARENT; self.nodes.len()];
        for (node, new) in self.nodes.iter().zip(&mut new_nodes) {
            if node.is_alive() {
                let slot = &mut next[new_names[node.name() as usize] as usize];
                *new = *slot;
                *slot += 1;
            }
        }
        drop(next);

        let mut nodes = vec![FileNode::new(NO_PARENT, 0, false, 0); self.alive_count];
        for (mut node, &new) in self.nodes.iter().copied().zip(&new_nodes) {
            if new != NO_PARENT {
                node.set_name(new_names[node.name() as usize]);
                if node.parent != NO_PARENT {
                    node.parent = new_nodes[node.parent as usize];
                }
                nodes[new as usize] = node;
            }
        }
        // Files are found by folder and name. Only folders need their number kept.
        self.frn_store.sort(|idx| {
            let new = *new_nodes.get(idx as usize)?;
            (new != NO_PARENT && nodes[new as usize].is_dir()).then_some(new)
        });
        self.nodes = nodes.into();
        self.groups = groups.into();
        self.renamed = Vec::new();
        self.loose = HashMap::new();
        self.roots.shrink_to_fit();
        self.cursors.shrink_to_fit();
    }
}
