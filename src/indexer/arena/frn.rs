use super::NO_PARENT;
use std::collections::HashMap;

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
        let previous = if let Ok(pos) = self.sorted_frns.binary_search(&frn) {
            self.delta
                .insert(frn, NO_PARENT)
                .unwrap_or(self.sorted_idxs[pos])
        } else {
            self.delta.remove(&frn)?
        };
        (previous != NO_PARENT).then_some(previous)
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
pub(super) struct FrnStore {
    volumes: Vec<VolumeFrnTable>,
}

impl FrnStore {
    #[inline]
    pub(super) fn get(&self, volume_id: u8, frn: u64) -> Option<u32> {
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
    pub(super) fn push_bulk(&mut self, volume_id: u8, frn: u64, idx: u32) {
        self.ensure_vol(volume_id).push_bulk(frn, idx);
    }

    #[inline]
    pub(super) fn insert(&mut self, volume_id: u8, frn: u64, idx: u32) {
        self.ensure_vol(volume_id).insert(frn, idx);
    }

    #[inline]
    pub(super) fn remove(&mut self, volume_id: u8, frn: u64) -> Option<u32> {
        self.volumes.get_mut(volume_id as usize)?.remove(frn)
    }

    pub(super) fn finalize_sorted(&mut self) {
        for v in &mut self.volumes {
            v.finalize_sorted();
        }
        self.volumes.shrink_to_fit();
    }

    pub(super) fn remap(&mut self, old_to_new: &[u32]) {
        for v in &mut self.volumes {
            v.remap(old_to_new);
        }
        self.volumes.shrink_to_fit();
    }

    pub(super) fn remove_matching_idx_all(&mut self, idx: u32) {
        for v in &mut self.volumes {
            v.remove_matching_idx(idx);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.volumes.iter().all(|v| v.is_empty())
    }

    pub(super) fn shrink_to_fit(&mut self) {
        for v in &mut self.volumes {
            v.shrink_to_fit();
        }
        self.volumes.shrink_to_fit();
    }
}
