use super::{join_child_path, should_skip_walk_entry_with_excludes, to_wide_null};
use crate::indexer::arena::FileArena;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};
use windows::core::PCWSTR;

const MAX_WORKERS: usize = 4;
/// An entry takes about 20 bytes, so this many take about 40 MB.
const MAX_WALK_ENTRIES: usize = 2_000_000;
const MAX_PENDING_LISTINGS: usize = 64;

/// How a walk treats the rest of the PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkPace {
    /// Nothing can be found until the walk is done.
    Full,
    /// Gives way to everything else that needs the CPU or the disk.
    Background,
}

/// Folders are numbered in the order they are queued, starting with the roots.
struct FoundDir {
    number: usize,
    path: String,
}

/// What one folder contains. The names share one buffer, since a disk has millions.
#[derive(Default)]
struct Listing {
    names: String,
    entries: Vec<(usize, bool)>,
}

impl Listing {
    fn iter(&self) -> impl Iterator<Item = (&str, bool)> {
        let mut rest = self.names.as_str();
        self.entries.iter().map(move |&(len, is_dir)| {
            let (name, after) = rest.split_at(len);
            rest = after;
            (name, is_dir)
        })
    }
}

struct WalkState {
    dirs: VecDeque<FoundDir>,
    /// Listings with the number of their folder, in the order their folders were numbered.
    listings: Vec<(usize, Listing)>,
    numbered_dirs: usize,
    active_workers: usize,
    done: bool,
}

struct Walk<'w> {
    state: Mutex<WalkState>,
    changed: Condvar,
    seen: AtomicUsize,
    roots: &'w [String],
    excludes: &'w [String],
    stop: &'w AtomicBool,
    progress: &'w AtomicUsize,
}

pub fn walk_roots_parallel(
    roots: &[PathBuf],
    stop: &Arc<AtomicBool>,
    progress_count: &Arc<AtomicUsize>,
) -> FileArena {
    walk_roots_parallel_with_excludes(roots, &[], stop, progress_count, WalkPace::Full)
}

pub fn walk_roots_parallel_with_excludes(
    roots: &[PathBuf],
    extra_excludes: &[String],
    stop: &Arc<AtomicBool>,
    progress_count: &Arc<AtomicUsize>,
    pace: WalkPace,
) -> FileArena {
    let excludes: Vec<String> = extra_excludes
        .iter()
        .map(|exclude| exclude.trim().to_lowercase())
        .filter(|exclude| !exclude.is_empty())
        .collect();
    let mut arena = FileArena::new();
    arena.begin_loading();
    let mut dir_nodes = Vec::new();
    let mut dirs = VecDeque::new();
    let mut root_paths = Vec::new();
    for (volume, root) in roots.iter().enumerate() {
        let path = root.to_string_lossy().into_owned();
        let node = arena.add_root(&path, volume.min(254) as u8, None);
        // The same folder may be configured twice.
        if !dir_nodes.contains(&node) {
            dirs.push_back(FoundDir {
                number: dir_nodes.len(),
                path: path.clone(),
            });
            dir_nodes.push(node);
            root_paths.push(path);
        }
    }

    let walk = Walk {
        state: Mutex::new(WalkState {
            numbered_dirs: dirs.len(),
            dirs,
            listings: Vec::new(),
            active_workers: 0,
            done: false,
        }),
        changed: Condvar::new(),
        seen: AtomicUsize::new(0),
        roots: &root_paths,
        excludes: &excludes,
        stop,
        progress: progress_count,
    };
    progress_count.store(0, Ordering::Relaxed);
    thread::scope(|scope| {
        for _ in 0..roots.len().clamp(2, MAX_WORKERS) {
            scope.spawn(|| {
                if pace == WalkPace::Background {
                    // SAFETY: The pseudo handle of this thread is always valid. The thread ends
                    // with the walk, so background mode does not have to be left again.
                    let _ = unsafe {
                        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN)
                    };
                }
                walk.work();
            });
        }
        while let Some(listings) = walk.next_listings() {
            for (dir, listing) in listings {
                let parent = dir_nodes[dir];
                for (name, is_dir) in listing.iter() {
                    let node = arena.add_child(parent, name, is_dir, 0, None);
                    if is_dir {
                        dir_nodes.push(node);
                    }
                }
            }
        }
    });
    drop(dir_nodes);
    arena.finish_loading();
    progress_count.store(arena.alive_count(), Ordering::Relaxed);
    arena
}

impl Walk<'_> {
    fn lock(&self) -> MutexGuard<'_, WalkState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'g>(&self, state: MutexGuard<'g, WalkState>) -> MutexGuard<'g, WalkState> {
        self.changed.wait(state).unwrap_or_else(|e| e.into_inner())
    }

    fn is_over(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.seen.load(Ordering::Relaxed) >= MAX_WALK_ENTRIES
    }

    /// What the workers found since the last call. `None` once the walk is over.
    fn next_listings(&self) -> Option<Vec<(usize, Listing)>> {
        let mut state = self.lock();
        while state.listings.is_empty() && !state.done {
            state = self.wait(state);
        }
        let listings = std::mem::take(&mut state.listings);
        self.changed.notify_all();
        (!listings.is_empty() && !self.stop.load(Ordering::Relaxed)).then_some(listings)
    }

    fn work(&self) {
        while let Some(dir) = self.next_dir() {
            let listing = self.list(&dir.path);
            self.report(dir, listing);
        }
    }

    fn next_dir(&self) -> Option<FoundDir> {
        let mut state = self.lock();
        loop {
            if self.is_over() || (state.dirs.is_empty() && state.active_workers == 0) {
                // Another worker may still have a listing to report.
                state.done |= state.active_workers == 0;
                self.changed.notify_all();
                return None;
            }
            if let Some(dir) = state.dirs.pop_front() {
                state.active_workers += 1;
                return Some(dir);
            }
            state = self.wait(state);
        }
    }

    fn report(&self, dir: FoundDir, listing: Listing) {
        let children: Vec<String> = listing
            .iter()
            .filter(|&(_, is_dir)| is_dir)
            .map(|(name, _)| join_child_path(&dir.path, name))
            .collect();
        let added = listing.entries.len();
        let mut state = self.lock();
        while state.listings.len() >= MAX_PENDING_LISTINGS && !self.stop.load(Ordering::Relaxed) {
            state = self.wait(state);
        }
        for path in children {
            let number = state.numbered_dirs;
            state.numbered_dirs += 1;
            state.dirs.push_back(FoundDir { number, path });
        }
        let seen = self.seen.fetch_add(added, Ordering::Relaxed) + added;
        self.progress.store(seen, Ordering::Relaxed);
        if added > 0 {
            state.listings.push((dir.number, listing));
        }
        state.active_workers -= 1;
        self.changed.notify_all();
    }

    fn list(&self, dir_path: &str) -> Listing {
        let mut listing = Listing::default();
        let pattern = to_wide_null(&join_child_path(dir_path, "*"));
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: `pattern` is NUL-terminated UTF-16 and `data` is valid writable storage.
        let handle = match unsafe {
            FindFirstFileExW(
                PCWSTR(pattern.as_ptr()),
                FindExInfoBasic,
                &mut data as *mut WIN32_FIND_DATAW as *mut c_void,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        } {
            Ok(handle) if handle != INVALID_HANDLE_VALUE => handle,
            _ => return listing,
        };
        loop {
            let len = data.cFileName.iter().position(|&unit| unit == 0);
            let name = String::from_utf16_lossy(&data.cFileName[..len.unwrap_or(260)]);
            let attrs = data.dwFileAttributes;
            let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
            let is_skipped =
                should_skip_walk_entry_with_excludes(&name, attrs, is_dir, self.excludes)
                    || (is_dir && self.is_other_root(dir_path, &name));
            if !is_skipped {
                listing.names.push_str(&name);
                listing.entries.push((name.len(), is_dir));
            }
            // SAFETY: `handle` is an open search handle from `FindFirstFileExW`.
            if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                break;
            }
        }
        // SAFETY: `handle` is valid and owned by this function.
        let _ = unsafe { FindClose(handle) };
        listing
    }

    /// A root inside another root is walked on its own, so it is not walked twice.
    fn is_other_root(&self, dir_path: &str, name: &str) -> bool {
        self.roots.len() > 1
            && self.roots.iter().any(|root| {
                let root = root.trim_end_matches('\\');
                root.rsplit_once('\\').is_some_and(|(parent, root_name)| {
                    root_name.eq_ignore_ascii_case(name)
                        && parent.eq_ignore_ascii_case(dir_path.trim_end_matches('\\'))
                })
            })
    }
}
