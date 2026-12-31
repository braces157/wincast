//! Boils a part of the journal down to what is different at its end.
//!
//! Programs write temporary files and rename or delete them a moment later, and Windows reports
//! each step several times. Only the last word on each name counts, so most of it cancels out.

use super::record::Record;
use crate::indexer::arena::FileArena;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};
use windows::Win32::System::Ioctl::{
    USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_HARD_LINK_CHANGE,
    USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};

/// The changes that matter here.
pub(super) const REASONS: u32 = USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_OLD_NAME
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_HARD_LINK_CHANGE;
/// Looking up a name on the disk takes as long as this many other changes.
const LOOKUP_WORK: usize = 40;

#[derive(Default)]
pub(super) struct Changes {
    /// In the order they happened, because folders can be moved into each other.
    folders: Vec<FolderChange>,
    /// Folders that will be in the index once `folders` is applied.
    new_folders: HashSet<u64>,
    files: Vec<FileChange>,
    /// Finds the entry in `files` by folder and lowercase name.
    places: HashMap<u64, usize>,
    /// How often a name has to be looked up on the disk, at most.
    lookups: usize,
    hasher: RandomState,
    names: String,
    name: String,
    last: Option<Event>,
}

struct FolderChange {
    frn: u64,
    /// Where it is now, and whether it was moved there. `None` if it is gone.
    place: Option<(u64, Range<usize>, bool)>,
}

struct FileChange {
    folder: u64,
    name: Range<usize>,
    state: FileState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FileState {
    There,
    Gone,
    /// The file has several names and one was added or removed. The journal does not say which.
    Unclear,
}

/// What a record says, apart from the name.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Event {
    frn: u64,
    folder: u64,
    state: FileState,
    attributes: u32,
}

impl Changes {
    /// How long `apply` will take, in changes that need no lookup.
    pub(super) fn work(&self) -> usize {
        self.folders.len() + self.files.len() + LOOKUP_WORK * self.lookups
    }

    pub(super) fn add(&mut self, arena: &FileArena, volume_id: u8, record: Record) {
        let has = |reason: u32| record.reason & reason != 0;
        let state = if has(USN_REASON_FILE_DELETE) {
            FileState::Gone
        } else if has(USN_REASON_RENAME_NEW_NAME) {
            FileState::There
        } else if has(USN_REASON_RENAME_OLD_NAME) {
            FileState::Gone
        } else if has(USN_REASON_FILE_CREATE) {
            FileState::There
        } else {
            FileState::Unclear
        };
        let event = Event {
            frn: record.frn,
            folder: record.parent_frn,
            state,
            attributes: record.attributes,
        };
        // Windows reports each step several times. Only names that are added to a file or removed
        // from it can follow each other and differ in nothing else.
        let is_repeated = self.last.replace(event) == Some(event) && state != FileState::Unclear;
        if record.frn == record.parent_frn || is_repeated {
            return;
        }
        let is_known = |this: &Self, frn: u64| {
            this.new_folders.contains(&frn) || arena.contains_frn(volume_id, frn)
        };
        let has_folder = is_known(self, record.parent_frn);
        if !record.is_dir() {
            if has_folder {
                record.name_into(&mut self.name);
                self.add_file(event);
            }
            return;
        }
        // A folder that is renamed keeps its number, so its old name says nothing new.
        let is_gone = has(USN_REASON_FILE_DELETE);
        if state != FileState::There && !is_gone {
            return;
        }
        record.name_into(&mut self.name);
        if !is_gone && has_folder && is_wanted(&self.name, record.attributes, true) {
            let name = self.names.len()..self.names.len() + self.name.len();
            self.names.push_str(&self.name);
            self.new_folders.insert(record.frn);
            self.folders.push(FolderChange {
                frn: record.frn,
                place: Some((record.parent_frn, name, has(USN_REASON_RENAME_NEW_NAME))),
            });
        } else if is_known(self, record.frn) {
            self.new_folders.remove(&record.frn);
            self.folders.push(FolderChange {
                frn: record.frn,
                place: None,
            });
        }
    }

    fn add_file(&mut self, event: Event) {
        let state = match is_wanted(&self.name, event.attributes, false) {
            true => event.state,
            false => FileState::Gone,
        };
        self.lookups += usize::from(state == FileState::Unclear);
        let place = self
            .hasher
            .hash_one((event.folder, self.name.to_lowercase()));
        let name = self.names.len()..self.names.len() + self.name.len();
        let at = *self.places.entry(place).or_insert(self.files.len());
        match self.files.get_mut(at) {
            Some(file) if self.names[file.name.clone()] == self.name => file.state = state,
            Some(file) => {
                self.names.push_str(&self.name);
                (file.name, file.state) = (name, state);
            }
            None => {
                self.names.push_str(&self.name);
                self.files.push(FileChange {
                    folder: event.folder,
                    name,
                    state,
                });
            }
        }
    }

    /// Brings the index up to date. `is_file` looks into a folder on the disk.
    ///
    /// Returns the folders that came from somewhere that is not indexed. What is inside them is
    /// not in the journal and has to be read from the disk.
    pub(super) fn apply(
        self,
        arena: &mut FileArena,
        volume_id: u8,
        mut is_file: impl FnMut(u64, &str) -> bool,
    ) -> Vec<u64> {
        let mut unread = Vec::new();
        arena.batch(|arena| {
            for change in &self.folders {
                let place = change.place.as_ref();
                let place = place.and_then(|(folder, name, was_moved)| {
                    Some((arena.get_frn(volume_id, *folder)?, name, *was_moved))
                });
                let Some((folder, name, was_moved)) = place else {
                    arena.remove_folder(volume_id, change.frn);
                    continue;
                };
                let name = &self.names[name.clone()];
                if arena.put_folder(volume_id, change.frn, folder, name) && was_moved {
                    unread.push(change.frn);
                }
            }
            for change in &self.files {
                let Some(folder) = arena.get_frn(volume_id, change.folder) else {
                    continue;
                };
                let name = &self.names[change.name.clone()];
                let is_there = match change.state {
                    FileState::There => true,
                    FileState::Gone => false,
                    FileState::Unclear => is_file(change.folder, name),
                };
                match is_there {
                    true => arena.put_file(folder, name),
                    false => arena.remove_file(folder, name),
                }
            }
        });
        unread
    }
}

/// Windows marks protected OS metadata, page files, `desktop.ini`, and legacy compatibility
/// junctions with both Hidden and System. Real folders like `AppData` (Hidden only) and
/// `AppData\Local` (System only) set at most one of these bits.
const PROTECTED_OS: u32 = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;

/// Directories skipped by the NTFS indexer: unsearchable OS stores and high-churn VCS,
/// dependency, and browser/GPU caches. User trees like `AppData`, `ProgramData`, and hidden
/// folders stay indexed.
const NTFS_SKIP_DIR_NAMES: &[&str] = &[
    "system volume information",
    "winsxs",
    "package cache",
    "msocache",
    "onedrivetemp",
    "node_modules",
    ".git",
    ".hg",
    ".svn",
    "__pycache__",
    "__macosx",
    "cache_data",
    "gpucache",
    "code cache",
    "dxcache",
    "shadercache",
    "glcache",
    "crashpad",
    "cachestorage",
    "service worker",
    "dawncache",
    "dawngraphitecache",
    "grshadercache",
    "graphitedawncache",
    "indexeddb",
    "webstorage",
    "blob storage",
    "local storage",
    "session storage",
];

pub(super) fn is_wanted(name: &str, attributes: u32, is_dir: bool) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.starts_with('$') {
        return false;
    }
    if (attributes & PROTECTED_OS) == PROTECTED_OS {
        return false;
    }
    if is_dir
        && NTFS_SKIP_DIR_NAMES
            .iter()
            .any(|skip| name.eq_ignore_ascii_case(skip))
    {
        return false;
    }
    true
}
