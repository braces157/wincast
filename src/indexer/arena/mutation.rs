use super::names::{lowercase, place_hash};
use super::{FileArena, FileNode, MAX_CHAIN, MAX_NAME_LEN, MAX_NODES, NO_PARENT};

/// A search reads the entries outside the sorted part one by one, so there may not be many.
const MAX_LOOSE: usize = 8_192;
/// Sorting an index that is in a file also means writing the file again. That can wait for a
/// quiet moment, unless there are more than this.
pub(super) const MAX_LOOSE_IN_FILE: usize = 65_536;
/// Changed parts of the file are copied to memory, which should not add up either.
const MAX_CHANGED_BYTES: usize = 4 * 1_024 * 1_024;

impl FileArena {
    pub fn add_root(&mut self, root_path: &str, volume_id: u8, frn: Option<u64>) -> u32 {
        let path = canonicalize_path(root_path);
        if !self
            .roots
            .iter()
            .any(|root| root.eq_ignore_ascii_case(&path))
        {
            self.roots.push(path.clone());
        }
        let idx = frn
            .and_then(|frn| self.get_frn(volume_id, frn))
            .or_else(|| self.find_child(NO_PARENT, &path))
            .unwrap_or_else(|| self.push_node(NO_PARENT, &path, true, 0));
        if let Some(frn) = frn {
            self.frn_store.insert(volume_id, frn, idx);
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
    ) -> u32 {
        let idx = self.push_child(parent, name, is_dir);
        if let Some(frn) = frn {
            self.frn_store.insert(volume_id, frn, idx);
        }
        idx
    }

    /// Adds an entry while its disk loads. Only folders are found by their number later.
    pub(crate) fn add_ntfs_node(
        &mut self,
        parent: u32,
        name: &str,
        is_dir: bool,
        volume_id: u8,
        frn: u64,
    ) -> u32 {
        let idx = self.push_child(parent, name, is_dir);
        if is_dir && idx != NO_PARENT {
            self.frn_store.push_bulk(volume_id, frn, idx);
        }
        idx
    }

    /// Applies many changes and cleans up once at the end.
    pub(crate) fn batch(&mut self, change: impl FnOnce(&mut Self)) {
        self.in_batch = true;
        change(self);
        self.in_batch = false;
        self.settle();
    }

    /// A folder was created here, or it was renamed or moved to here.
    /// True if it was not indexed before.
    pub(crate) fn put_folder(&mut self, volume_id: u8, frn: u64, parent: u32, name: &str) -> bool {
        let known = self.get_frn(volume_id, frn);
        if let Some(idx) = known {
            // If it cannot be there, then that place is about to be removed itself.
            if !self.move_node(idx, parent, name, true) {
                self.remove_node(idx);
            }
        } else {
            // Whatever had this name must be gone by now.
            if let Some(old) = self.find_child(parent, name) {
                self.remove_node(old);
            }
            let idx = self.push_child(parent, name, true);
            self.frn_store.insert(volume_id, frn, idx);
        }
        self.settle();
        known.is_none()
    }

    /// A folder is gone, together with everything in it.
    pub(crate) fn remove_folder(&mut self, volume_id: u8, frn: u64) {
        let found = self.get_frn(volume_id, frn);
        self.frn_store.remove(volume_id, frn);
        self.remove_found(found);
    }

    /// There is a file with this name in the folder.
    pub(crate) fn put_file(&mut self, parent: u32, name: &str) {
        let same: Vec<u32> = self.children(parent, name).collect();
        let is_file = |idx: &u32| !self.nodes[*idx as usize].is_dir();
        let file = same.iter().copied().find(is_file);
        for idx in same.into_iter().filter(|&idx| Some(idx) != file) {
            self.remove_node(idx);
        }
        match file {
            Some(idx) => _ = self.move_node(idx, parent, name, false),
            None => _ = self.push_child(parent, name, false),
        }
        self.settle();
    }

    /// There is no file with this name in the folder any more.
    pub(crate) fn remove_file(&mut self, parent: u32, name: &str) {
        let same: Vec<u32> = self.children(parent, name).collect();
        for idx in same {
            if !self.nodes[idx as usize].is_dir() {
                self.remove_node(idx);
            }
        }
        self.settle();
    }

    pub fn upsert_by_path(&mut self, full_path: &str, is_dir: bool, volume_id: u8) -> bool {
        let path = canonicalize_path(full_path);
        let added = self.ensure_path(&path, is_dir, volume_id).is_some();
        self.settle();
        added
    }

    pub fn remove_by_path(&mut self, full_path: &str) -> bool {
        let found = self.find_path(&canonicalize_path(full_path));
        self.remove_found(found)
    }

    pub fn rename_by_path(
        &mut self,
        old_path: &str,
        new_path: &str,
        is_dir: bool,
        volume_id: u8,
    ) -> bool {
        let old_path = canonicalize_path(old_path);
        let new_path = canonicalize_path(new_path);
        if old_path.is_empty() || new_path.is_empty() {
            return false;
        }
        let mut renamed = false;
        if let Some(idx) = self.find_path(&old_path)
            && old_path != new_path
        {
            renamed = new_path.rsplit_once('\\').is_some_and(|(parent, name)| {
                let parent = self.ensure_path(&canonicalize_path(parent), true, volume_id);
                parent.is_some_and(|parent| self.move_node(idx, parent, name, is_dir))
            });
            if !renamed {
                self.remove_node(idx);
            }
        }
        let changed = renamed || self.ensure_path(&new_path, is_dir, volume_id).is_some();
        self.settle();
        changed
    }

    fn find_child(&self, parent: u32, name: &str) -> Option<u32> {
        if let Some(names) = &self.loading {
            // Only the few roots are looked up while loading, and they come first.
            let lower = lowercase(name);
            let is_it = |idx: &u32| {
                let node = self.nodes[*idx as usize];
                node.parent == parent
                    && node.is_alive()
                    && lowercase(names.get(node.name())) == lower
            };
            return (0..self.nodes.len() as u32).find(is_it);
        }
        self.children(parent, name).next()
    }

    /// The entries called `name` directly inside `parent`. There is at most one, except after a
    /// scan: when a file is replaced while the disk is read, both may have been found.
    fn children(&self, parent: u32, name: &str) -> impl Iterator<Item = u32> {
        let lower = lowercase(truncate_utf8(name, MAX_NAME_LEN));
        let loose = self.loose.get(&place_hash(parent, &lower)).copied();
        let sorted = self.names.same_as(self.sorted_names(), &lower);
        let is_inside = move |idx: &u32| {
            let node = self.nodes[*idx as usize];
            node.parent == parent && node.is_alive()
        };
        let is_loose = move |idx: &u32| {
            is_inside(idx) && self.names.lower(self.nodes[*idx as usize].name()) == lower
        };
        let sorted = sorted.flat_map(|id| self.group(id)).filter(is_inside);
        sorted.chain(loose.into_iter().filter(is_loose))
    }

    pub(super) fn find_path(&self, path: &str) -> Option<u32> {
        let (root, below) = self.split_root(path)?;
        path_parts(below).try_fold(root, |dir, name| self.find_child(dir, name))
    }

    /// The node at `path`, added together with any missing folders above it.
    fn ensure_path(&mut self, path: &str, is_dir: bool, volume_id: u8) -> Option<u32> {
        let (mut idx, below) = match self.split_root(path) {
            Some(found) => found,
            None => {
                let drive = path.get(..2).filter(|drive| is_drive_prefix(drive))?;
                (self.add_root(drive, volume_id, None), &path[2..])
            }
        };
        let mut parts = path_parts(below).peekable();
        let mut may_exist = true;
        while let Some(name) = parts.next() {
            let is_dir = is_dir || parts.peek().is_some();
            let found = may_exist.then(|| self.find_child(idx, name)).flatten();
            may_exist = found.is_some();
            idx = match found {
                Some(child) => {
                    self.set_kind(child, is_dir);
                    child
                }
                None => self.push_child(idx, name, is_dir),
            };
        }
        (idx != NO_PARENT).then_some(idx)
    }

    /// The innermost root that contains `path`, and the rest of the path below it.
    fn split_root<'p>(&self, path: &'p str) -> Option<(u32, &'p str)> {
        let (root, below) = self
            .roots
            .iter()
            .filter_map(|root| Some((root, path_below(path, root)?)))
            .max_by_key(|(root, _)| root.len())?;
        Some((self.find_child(NO_PARENT, root)?, below))
    }

    fn push_child(&mut self, parent: u32, name: &str, is_dir: bool) -> u32 {
        let depth = self.node_depth(parent).saturating_add(1);
        self.push_node(parent, name, is_dir, depth)
    }

    /// Returns `NO_PARENT` when the index is full or the entry has no folder to go in.
    fn push_node(&mut self, parent: u32, name: &str, is_dir: bool, depth: u8) -> u32 {
        let name = truncate_utf8(name, MAX_NAME_LEN);
        let is_orphan = parent == NO_PARENT && depth > 0;
        let is_full = match &self.loading {
            Some(names) => names.is_full(name.len()),
            None => self.names.is_full(name.len()),
        };
        if is_orphan || is_full || self.nodes.len() >= MAX_NODES {
            return NO_PARENT;
        }
        let idx = self.nodes.len() as u32;
        let name = match &mut self.loading {
            Some(names) => names.add(name),
            None => {
                let lower = lowercase(name);
                self.loose.insert(place_hash(parent, &lower), idx);
                self.nodes.grow_gently(1);
                self.intern(name, &lower)
            }
        };
        self.nodes.push(FileNode::new(parent, name, is_dir, depth));
        self.alive_count += 1;
        idx
    }

    fn intern(&mut self, name: &str, lower: &str) -> u32 {
        let mut known = self.names.same_as(self.sorted_names(), lower);
        known
            .find(|&id| self.names.real(id) == name)
            .unwrap_or_else(|| self.names.push(name))
    }

    /// Renames or moves an entry. Anything that already has the new name is replaced.
    fn move_node(&mut self, idx: u32, parent: u32, name: &str, is_dir: bool) -> bool {
        if name.is_empty() || !self.can_contain(parent, idx) {
            return false;
        }
        let old = self.nodes[idx as usize];
        let name = truncate_utf8(name, MAX_NAME_LEN);
        let is_there = old.parent == parent && self.names.real(old.name()) == name;
        if is_there && old.is_dir() == is_dir {
            // Windows reports most changes several times.
            return true;
        }
        if let Some(other) = self.find_child(parent, name)
            && other != idx
        {
            self.remove_node(other);
        }
        let lower = lowercase(name);
        self.loose.insert(place_hash(parent, &lower), idx);
        let name = self.intern(name, &lower);
        let depth = self.node_depth(parent).saturating_add(1);
        self.set_kind(idx, is_dir);
        let node = self.nodes.edit(idx as usize);
        node.parent = parent;
        node.set_name(name);
        node.set_depth(depth);
        let depth_changed = node.depth() != old.depth();
        if name != old.name() && idx < self.grouped_nodes() {
            let group = self.groups.partition_point(|&start| start <= idx) as u32 - 1;
            if old.name() == group {
                self.renamed.push(idx);
            } else if name == group {
                self.renamed.retain(|&other| other != idx);
            }
        }
        if depth_changed && old.is_dir() {
            self.changed_dirs.push(idx);
        }
        true
    }

    /// Whether `parent` exists and is not inside `idx` itself.
    fn can_contain(&self, parent: u32, idx: u32) -> bool {
        self.nodes
            .get(parent as usize)
            .is_some_and(|node| node.is_alive())
            && self.chain(parent).all(|(above, _)| above != idx)
            && self.chain(parent).count() < MAX_CHAIN
    }

    fn set_kind(&mut self, idx: u32, is_dir: bool) {
        let was_dir = self.nodes[idx as usize].is_dir();
        if was_dir == is_dir {
            return;
        }
        if was_dir {
            // A file took the place of a folder, so nothing is in there any more.
            self.changed_dirs.push(idx);
        }
        self.nodes.edit(idx as usize).set_dir(is_dir);
    }

    fn remove_found(&mut self, found: Option<u32>) -> bool {
        if let Some(idx) = found {
            self.remove_node(idx);
            self.settle();
        }
        found.is_some()
    }

    fn remove_node(&mut self, idx: u32) {
        let node = self.nodes[idx as usize];
        if !node.is_alive() {
            return;
        }
        self.nodes.edit(idx as usize).kill();
        self.alive_count -= 1;
        if node.is_dir() {
            self.changed_dirs.push(idx);
        }
    }

    fn settle(&mut self) {
        if self.in_batch || self.loading.is_some() {
            return;
        }
        self.update_contents();
        let max_loose = match self.nodes.is_in_file() {
            true => MAX_LOOSE_IN_FILE,
            false => MAX_LOOSE,
        };
        if self.is_mostly_dead() || self.loose_count() > max_loose {
            self.compact();
        }
    }

    fn is_mostly_dead(&self) -> bool {
        let dead = self.nodes.len() - self.alive_count;
        dead > 10_000 && dead > self.nodes.len() / 4
    }

    /// Whether the index should be sorted again as soon as there is time for it.
    pub(crate) fn is_untidy(&self) -> bool {
        self.is_mostly_dead()
            || self.loose_count() > MAX_LOOSE
            || self.nodes.changed_bytes() > MAX_CHANGED_BYTES
    }

    /// Passes on to what is inside a folder that it was removed or moved. That is the only change
    /// Windows reports. Each level takes one pass over everything, so no list of children is needed
    /// and it makes no difference how many folders there are.
    pub(super) fn update_contents(&mut self) {
        let changed = std::mem::take(&mut self.changed_dirs);
        if changed.is_empty() {
            return;
        }
        let mut reached = vec![0u64; self.nodes.len().div_ceil(64)];
        for dir in changed {
            reached[dir as usize / 64] |= 1 << (dir % 64);
        }
        let mut go_on = true;
        while std::mem::take(&mut go_on) {
            let is_inside = |node: &FileNode| {
                let word = reached.get(node.parent as usize / 64);
                word.is_some_and(|word| word >> (node.parent % 64) & 1 == 1)
            };
            let nodes = self.nodes.iter().enumerate();
            let inside: Vec<usize> = nodes
                .filter(|(_, node)| node.is_alive() && is_inside(node))
                .map(|(idx, _)| idx)
                .collect();
            for idx in inside {
                let node = self.nodes[idx];
                let folder = self.nodes[node.parent as usize];
                let mut new = node;
                new.set_depth(folder.depth().saturating_add(1));
                if !folder.is_alive() || !folder.is_dir() {
                    new.kill();
                    self.alive_count -= 1;
                } else if new.depth() == node.depth() {
                    continue;
                }
                *self.nodes.edit(idx) = new;
                if new.is_dir() {
                    reached[idx / 64] |= 1 << (idx % 64);
                    go_on = true;
                }
            }
        }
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

fn path_parts(path: &str) -> impl Iterator<Item = &str> {
    path.split('\\').filter(|part| !part.is_empty())
}

/// The part of `path` below `root`, or `None` when it is somewhere else.
fn path_below<'p>(path: &'p str, root: &str) -> Option<&'p str> {
    let (head, below) = path.split_at_checked(root.len())?;
    let is_whole_name = root.ends_with('\\') || below.is_empty() || below.starts_with('\\');
    (is_whole_name && lowercase(head) == lowercase(root)).then_some(below)
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    &s[..s.floor_char_boundary(max_bytes)]
}
