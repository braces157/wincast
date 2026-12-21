use super::{
    FLAG_ALIVE, FLAG_IS_DIR, FLAG_NON_ASCII, FileArena, FileNode, MAX_NAME_LEN, NAMES_INTERN_SLOTS,
    NO_PARENT, hash_path_lower,
};
use crate::indexer::query::hash_ext_raw;

impl FileArena {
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
        if let Some(idx) = self.path_index.remove(&h) {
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

    pub(super) fn mark_dead(&mut self, idx: u32) {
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
                    if let std::collections::hash_map::Entry::Occupied(entry) =
                        self.path_index.entry(h)
                        && *entry.get() == idx
                    {
                        entry.remove();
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

#[inline]
fn intern_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
