use super::NO_PARENT;
use super::column::Column;
use std::collections::HashMap;

/// Finds the folders of one volume by the number that the file system gave them.
///
/// Two sorted lists need 12 bytes for each folder. Later changes shadow them, and `NO_PARENT`
/// marks a folder that is gone.
#[derive(Default)]
pub(super) struct VolumeFrnTable {
    pub(super) frns: Column<u64>,
    pub(super) nodes: Column<u32>,
    pub(super) changes: HashMap<u64, u32>,
}

impl VolumeFrnTable {
    #[inline]
    fn get(&self, frn: u64) -> Option<u32> {
        let node = match self.changes.get(&frn) {
            Some(&node) => node,
            None => self.nodes[self.frns.binary_search(&frn).ok()?],
        };
        (node != NO_PARENT).then_some(node)
    }

    /// Both lists with the changes sorted in, and each node replaced by its new number.
    /// `None` drops the folder.
    pub(super) fn sorted(&self, new_node: impl Fn(u32) -> Option<u32>) -> (Vec<u64>, Vec<u32>) {
        let unchanged = self.frns.iter().zip(&*self.nodes);
        let unchanged = unchanged.filter(|(frn, _)| !self.changes.contains_key(frn));
        let mut pairs = Vec::with_capacity(self.frns.len() + self.changes.len());
        for (&frn, &node) in unchanged.chain(&self.changes) {
            if node != NO_PARENT {
                pairs.extend(new_node(node).map(|node| (frn, node)));
            }
        }
        // The last one counts if a number appeared twice while loading.
        pairs.sort_by_key(|&(frn, _)| frn);
        pairs.dedup_by(|later, kept| {
            let is_same = later.0 == kept.0;
            if is_same {
                kept.1 = later.1;
            }
            is_same
        });
        pairs.into_iter().unzip()
    }
}

#[derive(Default)]
pub(super) struct FrnStore {
    pub(super) volumes: Vec<VolumeFrnTable>,
}

impl FrnStore {
    #[inline]
    pub(super) fn get(&self, volume_id: u8, frn: u64) -> Option<u32> {
        self.volumes.get(volume_id as usize)?.get(frn)
    }

    fn volume(&mut self, volume_id: u8) -> &mut VolumeFrnTable {
        let at = volume_id as usize;
        if self.volumes.len() <= at {
            self.volumes.resize_with(at + 1, VolumeFrnTable::default);
        }
        &mut self.volumes[at]
    }

    /// Adds a folder while its disk loads. It is found once everything is sorted.
    pub(super) fn push_bulk(&mut self, volume_id: u8, frn: u64, node: u32) {
        let volume = self.volume(volume_id);
        volume.frns.push(frn);
        volume.nodes.push(node);
    }

    pub(super) fn insert(&mut self, volume_id: u8, frn: u64, node: u32) {
        self.volume(volume_id).changes.insert(frn, node);
    }

    pub(super) fn remove(&mut self, volume_id: u8, frn: u64) {
        let volume = self.volume(volume_id);
        match volume.frns.binary_search(&frn) {
            Ok(_) => volume.changes.insert(frn, NO_PARENT),
            Err(_) => volume.changes.remove(&frn),
        };
    }

    /// Sorts in the changes and replaces each node by its new number.
    pub(super) fn sort(&mut self, new_node: impl Fn(u32) -> Option<u32>) {
        for volume in &mut self.volumes {
            let (frns, nodes) = volume.sorted(&new_node);
            *volume = VolumeFrnTable {
                frns: frns.into(),
                nodes: nodes.into(),
                changes: HashMap::new(),
            };
        }
    }
}
