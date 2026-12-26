//! Everything the service does besides talking to the app: it reads the disks once, keeps the
//! index in a file and otherwise sleeps.

use super::codec::encode_status_response;
use crate::indexer::arena::{FileArena, FileHit, VolumeCursor, remove_unfinished};
use crate::indexer::ntfs_usn::{
    Disks, Follower, JournalLost, ScanPace, backlog, scan_disks, skip_lost, unix_seconds,
};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{GetProcessHeap, HEAP_FLAGS, HeapCompact};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, SetEvent, WaitForMultipleObjects,
};
use windows::core::PCWSTR;

/// How often to look whether the journals fill up. That is one short question to each volume.
const CHECK_INTERVAL: Duration = Duration::from_secs(10);
/// Changes are applied before a search. Without one they may add up to this many bytes, which is
/// a small part of what a journal holds.
pub(super) const MAX_BACKLOG: u64 = 2 * 1_024 * 1_024;
/// How long a search may wait for the latest changes.
const SEARCH_PATIENCE: Duration = Duration::from_millis(30);
const STEP: Duration = Duration::from_millis(50);
/// Nobody has searched for this long, so cleaning up will not be noticed.
const QUIET_TIME: Duration = Duration::from_secs(30);
/// Some changes are not in the journal, such as a file that becomes a system file.
const MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
/// Nobody asked for a scan, so it may take at most this share of the time.
const MIN_SCAN_INTERVAL: Duration = Duration::from_secs(10 * 60);
const SCAN_COST_FACTOR: u32 = 50;
/// Windows has enough to do right after it starts.
const STARTUP_TIME: Duration = Duration::from_secs(5 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const SAVE_RETRY_INTERVAL: Duration = Duration::from_secs(10 * 60);

pub(super) struct ServiceShared {
    state: Mutex<State>,
    disks: Box<dyn Disks>,
    /// Where the index is kept. Without a place it stays in memory.
    path: Option<PathBuf>,
    wake: Signal,
}

#[derive(Default)]
struct State {
    index: Option<Index>,
    is_rebuild_wanted: bool,
    last_search: Option<Instant>,
    /// Whether memory was used that Windows can have back.
    is_untrimmed: bool,
    next_scan: Option<Instant>,
    next_save: Option<Instant>,
    /// The drives there are now, and a number that changes when one comes or goes.
    letters: String,
    fingerprint: u32,
}

impl State {
    fn needs_scan(&self) -> bool {
        let Some(index) = &self.index else {
            return true;
        };
        let is_outdated = index.age() > MAX_AGE_SECS || index.arena.drives != self.letters;
        let is_time = self.next_scan.is_none_or(|time| Instant::now() >= time);
        self.is_rebuild_wanted || (is_outdated && is_time)
    }
}

struct Index {
    /// The time of its scan is 0 if changes are missing in it.
    arena: FileArena,
    follower: Follower,
    /// How far the journals were followed when the file was written.
    saved: Option<Vec<VolumeCursor>>,
}

impl Index {
    fn new(arena: FileArena) -> Self {
        Self {
            arena,
            follower: Follower::default(),
            saved: None,
        }
    }

    fn age(&self) -> u64 {
        unix_seconds().saturating_sub(self.arena.scanned_at)
    }

    /// Brings the index up to date. Returns false if there is more to do than fits in the time.
    fn catch_up(&mut self, disks: &dyn Disks, time: Duration) -> bool {
        let deadline = Instant::now() + time;
        let result = self.follower.catch_up(&mut self.arena, disks, deadline);
        result.unwrap_or_else(|JournalLost| {
            self.skip_lost(disks);
            true
        })
    }

    /// Follows the journals from here on. What was missed is found by the next scan.
    fn skip_lost(&mut self, disks: &dyn Disks) {
        skip_lost(&mut self.arena, disks);
        self.arena.scanned_at = 0;
    }

    /// Goes on with the index in its file, which must be the same as the one in memory.
    fn use_file(&mut self, path: &Path) -> Result<()> {
        self.arena = FileArena::use_snapshot(path)?;
        self.saved = Some(self.arena.cursors.clone());
        Ok(())
    }

    /// Whether the file is so recent that the next start can read the rest from the journals.
    fn is_saved(&self, disks: &dyn Disks) -> bool {
        let Some(saved) = &self.saved else {
            return false;
        };
        let followed = self.arena.cursors.iter().zip(saved);
        let followed = followed.map(|(now, then)| now.next_usn.abs_diff(then.next_usn));
        let followed: u64 = followed.sum();
        backlog(&self.arena, disks).is_ok_and(|bytes| followed + bytes <= MAX_BACKLOG)
    }
}

impl ServiceShared {
    pub(super) fn new(disks: Box<dyn Disks>, path: Option<PathBuf>) -> Result<Self> {
        Ok(Self {
            state: Mutex::default(),
            disks,
            path,
            wake: Signal::new()?,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn request_rebuild(&self) {
        self.lock().is_rebuild_wanted = true;
        self.wake.set();
    }

    pub(super) fn status_response(&self) -> Vec<u8> {
        match &self.lock().index {
            Some(index) => {
                let letters = index.arena.cursors.iter();
                let letters: Vec<char> = letters.map(|cursor| cursor.drive_letter.into()).collect();
                encode_status_response(true, index.arena.alive_count() as u64, &letters)
            }
            None => encode_status_response(false, 0, &[]),
        }
    }

    /// `None` while there is no index yet.
    pub(super) fn search(
        &self,
        query: &str,
        limit: usize,
        is_cancelled: impl Fn() -> bool,
    ) -> Option<Vec<FileHit>> {
        let state = &mut *self.lock();
        let index = state.index.as_mut()?;
        state.last_search = Some(Instant::now());
        state.is_untrimmed = true;
        index.catch_up(&*self.disks, SEARCH_PATIENCE);
        Some(index.arena.search(query, limit, is_cancelled))
    }

    /// Runs until the service stops.
    pub(super) fn keep_index(&self, stop: &AtomicBool, stop_event: HANDLE) {
        self.open_saved();
        while !stop.load(Ordering::Relaxed) {
            self.look_for_drives();
            let needs_scan = self.lock().needs_scan();
            let wait = match needs_scan {
                true if self.scan(stop).is_err() => RETRY_INTERVAL,
                false if self.look_after_index() => CHECK_INTERVAL,
                // A search that waits gets its turn.
                _ => Duration::from_millis(1),
            };
            // SAFETY: Both events are open for as long as this runs.
            unsafe {
                WaitForMultipleObjects(&[stop_event, self.wake.0], false, wait.as_millis() as u32)
            };
        }
        self.save_for_next_start();
    }

    /// Answers can start right away with the index of the last time.
    pub(super) fn open_saved(&self) {
        let Some(path) = &self.path else {
            return;
        };
        remove_unfinished(path);
        let mut index = Index::new(FileArena::new());
        if index.use_file(path).is_err() {
            return;
        }
        // An outdated one is better than none until the disks were read again.
        if backlog(&index.arena, &*self.disks).is_err() {
            index.skip_lost(&*self.disks);
        }
        let is_complete = index.arena.scanned_at > 0;
        let mut state = self.lock();
        state.next_scan = is_complete.then(|| Instant::now() + STARTUP_TIME);
        state.index = Some(index);
        state.is_untrimmed = true;
    }

    /// Notices drives that come or go.
    pub(super) fn look_for_drives(&self) {
        let fingerprint = self.disks.fingerprint();
        if self.lock().fingerprint == fingerprint {
            return;
        }
        // This takes a while if a disk has to spin up, so no search may have to wait for it.
        let letters = self.disks.letters();
        let mut state = self.lock();
        (state.letters, state.fingerprint) = (letters, fingerprint);
    }

    /// Reads all disks. The old index answers until the new one is ready.
    pub(super) fn scan(&self, stop: &AtomicBool) -> Result<()> {
        let started = Instant::now();
        let pace = {
            let mut state = self.lock();
            state.is_rebuild_wanted = false;
            match state.index {
                Some(_) => ScanPace::Background,
                None => ScanPace::Full,
            }
        };
        let result = self.scan_with(stop, pace);
        let pause = (started.elapsed() * SCAN_COST_FACTOR).max(MIN_SCAN_INTERVAL);
        self.lock().next_scan = Some(Instant::now() + pause);
        result
    }

    fn scan_with(&self, stop: &AtomicBool, pace: ScanPace) -> Result<()> {
        let arena = scan_disks(&*self.disks, stop, pace)?;
        let mut index = Index::new(arena);
        while !index.catch_up(&*self.disks, STEP) && !stop.load(Ordering::Relaxed) {}
        let new_file = self.path.as_deref();
        let new_file = new_file.and_then(|path| index.arena.write_beside(path).ok());

        let mut state = self.lock();
        // This lets go of the old file, so that the new one can take its place.
        let index = state.index.insert(index);
        if let (Some(new_file), Some(path)) = (new_file, &self.path)
            && new_file.put_in_place().is_ok()
        {
            // If this fails, the index just stays in memory.
            let _ = index.use_file(path);
        }
        state.is_untrimmed = true;
        Ok(())
    }

    /// Keeps the journals from overflowing, and cleans up when nobody is searching.
    /// Returns false if there is more to do right now.
    pub(super) fn look_after_index(&self) -> bool {
        let state = &mut *self.lock();
        let Some(index) = &mut state.index else {
            return false;
        };
        match backlog(&index.arena, &*self.disks) {
            Ok(bytes) if bytes > MAX_BACKLOG || index.follower.has_unread_folders() => {
                state.is_untrimmed = true;
                if !index.catch_up(&*self.disks, STEP) {
                    return false;
                }
            }
            Ok(_) => {}
            Err(JournalLost) => index.skip_lost(&*self.disks),
        }
        let is_quiet = state
            .last_search
            .is_none_or(|time| time.elapsed() >= QUIET_TIME);
        if !is_quiet {
            return true;
        }
        let can_save = state.next_save.is_none_or(|time| Instant::now() >= time);
        if let Some(path) = &self.path
            && (index.arena.is_untidy() || !index.arena.is_in_file())
            && can_save
        {
            // Once it is sorted again it is in memory, and the file is free to be replaced.
            index.arena.compact();
            let saved = index.arena.save_snapshot(path);
            if saved.and_then(|()| index.use_file(path)).is_err() {
                state.next_save = Some(Instant::now() + SAVE_RETRY_INTERVAL);
            }
            state.is_untrimmed = true;
        }
        if std::mem::take(&mut state.is_untrimmed) {
            give_memory_back();
        }
        true
    }

    /// Saves the index if the file is too old to go on from there.
    pub(super) fn save_for_next_start(&self) {
        let Some(mut index) = self.lock().index.take() else {
            return;
        };
        let Some(path) = &self.path else {
            return;
        };
        let was_complete = index.arena.scanned_at > 0;
        if was_complete && index.is_saved(&*self.disks) {
            return;
        }
        let is_done = index.catch_up(&*self.disks, Duration::from_secs(1));
        if !is_done && index.follower.has_unread_folders() {
            index.arena.scanned_at = 0;
        }
        let new_file = index.arena.write_beside(path);
        drop(index);
        let _ = new_file.and_then(|file| file.put_in_place());
    }
}

#[cfg(test)]
impl ServiceShared {
    pub(super) fn needs_scan(&self) -> bool {
        self.lock().needs_scan()
    }

    pub(super) fn allow_next_scan(&self) {
        self.lock().next_scan = None;
    }
}

/// Returns memory that was only needed for a moment.
fn give_memory_back() {
    // SAFETY: Both calls only affect this process, and nothing refers to free heap memory.
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, HEAP_FLAGS(0));
        }
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

/// An event that wakes one waiting thread.
struct Signal(HANDLE);

// SAFETY: Events are made to be used from several threads.
unsafe impl Send for Signal {}
unsafe impl Sync for Signal {}

impl Signal {
    fn new() -> Result<Self> {
        // SAFETY: Creates an event without a name.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) };
        event.map(Self).context("create an event")
    }

    fn set(&self) {
        // SAFETY: The event is open for as long as this exists.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: Nobody else owns this handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
