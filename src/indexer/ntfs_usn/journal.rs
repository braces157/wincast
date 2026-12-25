use super::IOCTL_BUF_SIZE;
use super::changes::{Changes, REASONS, is_wanted};
use super::record::{split_answer, visit_records};
use super::volume::{Disks, Journal, ReadError, Volume};
use crate::indexer::arena::{FileArena, VolumeCursor};
use std::time::Instant;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

/// More changes than this are applied in several steps, so that they do not pile up in memory
/// and no search has to wait for all of them.
const MAX_CHANGES: usize = 20_000;

/// The changes since the last time are not known any more, so the disks must be read again.
#[derive(Debug)]
pub(in crate::indexer) struct JournalLost;

/// Keeps an index up to date with the change journals of its volumes.
///
/// It only does something when it is asked to. The journals remember the changes until then.
#[derive(Default)]
pub(in crate::indexer) struct Follower {
    /// Folders whose contents still have to be read, with the id of their volume.
    unread: Vec<(u8, u64)>,
}

/// How many bytes of the journals were not looked at yet.
pub(in crate::indexer) fn backlog(
    arena: &FileArena,
    disks: &dyn Disks,
) -> Result<u64, JournalLost> {
    let mut bytes = 0;
    for cursor in &arena.cursors {
        // A volume that cannot be reached at the moment may come back.
        let Ok(journal) = journal(cursor, disks) else {
            continue;
        };
        if journal.id != cursor.journal_id || cursor.next_usn < journal.first_usn {
            return Err(JournalLost);
        }
        bytes += journal.next_usn.abs_diff(cursor.next_usn);
    }
    Ok(bytes)
}

/// Goes on from now after changes were lost. The index is incomplete until the next scan.
pub(in crate::indexer) fn skip_lost(arena: &mut FileArena, disks: &dyn Disks) {
    for cursor in &mut arena.cursors {
        if let Ok(journal) = journal(cursor, disks) {
            (cursor.journal_id, cursor.next_usn) = (journal.id, journal.next_usn);
        }
    }
}

fn journal(cursor: &VolumeCursor, disks: &dyn Disks) -> anyhow::Result<Journal> {
    disks.open(cursor.drive_letter.into())?.journal()
}

impl Follower {
    /// Whether folders are left whose contents are missing in the index.
    pub(in crate::indexer) fn has_unread_folders(&self) -> bool {
        !self.unread.is_empty()
    }

    /// Applies everything that has happened since the last time.
    /// Returns false if the time is up before everything is done.
    pub(in crate::indexer) fn catch_up(
        &mut self,
        arena: &mut FileArena,
        disks: &dyn Disks,
        deadline: Instant,
    ) -> Result<bool, JournalLost> {
        let mut buf = vec![0; IOCTL_BUF_SIZE];
        for at in 0..arena.cursors.len() {
            // Perhaps the drive is gone or locked. Its journal waits if it comes back.
            let Ok(mut volume) = disks.open(arena.cursors[at].drive_letter.into()) else {
                continue;
            };
            while !self.read_changes(arena, at, &mut *volume, &mut buf, deadline)? {
                if Instant::now() >= deadline {
                    return Ok(false);
                }
            }
        }
        while let Some((volume_id, folder)) = self.unread.pop() {
            self.read_folder(arena, disks, volume_id, folder);
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(self.unread.is_empty())
    }

    /// Reads and applies the next changes of one volume. True when there are no more.
    fn read_changes(
        &mut self,
        arena: &mut FileArena,
        at: usize,
        volume: &mut dyn Volume,
        buf: &mut [u8],
        deadline: Instant,
    ) -> Result<bool, JournalLost> {
        let mut cursor = arena.cursors[at];
        let mut changes = Changes::default();
        let is_done = loop {
            let answer = volume.read_journal(cursor.journal_id, cursor.next_usn, REASONS, buf);
            let answer = match answer {
                Ok(answer) => answer,
                Err(ReadError::Lost) => return Err(JournalLost),
                Err(ReadError::Failed) => break true,
            };
            let read = split_answer(answer).and_then(|(next, records)| {
                visit_records(records, |record| {
                    changes.add(arena, cursor.volume_id, record);
                })?;
                Ok((next as i64, records.is_empty()))
            });
            // Nothing of a damaged answer is applied.
            let Ok((next_usn, is_last)) = read else {
                return Err(JournalLost);
            };
            cursor.next_usn = next_usn;
            if is_last || changes.work() >= MAX_CHANGES || Instant::now() >= deadline {
                break is_last;
            }
        };
        let is_file = |folder: u64, name: &str| volume.is_file(folder, name);
        let unread = changes.apply(arena, cursor.volume_id, is_file);
        self.unread
            .extend(unread.into_iter().map(|folder| (cursor.volume_id, folder)));
        arena.cursors[at] = cursor;
        Ok(is_done)
    }

    fn read_folder(
        &mut self,
        arena: &mut FileArena,
        disks: &dyn Disks,
        volume_id: u8,
        folder: u64,
    ) {
        let mut cursors = arena.cursors.iter();
        let Some(cursor) = cursors.find(|cursor| cursor.volume_id == volume_id) else {
            return;
        };
        let volume = disks.open(cursor.drive_letter.into());
        // It may be gone again, or not open to us.
        let Ok(entries) = volume.and_then(|mut volume| volume.read_folder(folder)) else {
            return;
        };
        arena.batch(|arena| {
            let Some(parent) = arena.get_frn(volume_id, folder) else {
                return;
            };
            for entry in entries {
                let is_dir = entry.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
                if !is_wanted(&entry.name, entry.attributes, is_dir) {
                    continue;
                }
                if !is_dir {
                    arena.put_file(parent, &entry.name);
                } else if arena.put_folder(volume_id, entry.frn, parent, &entry.name) {
                    self.unread.push((volume_id, entry.frn));
                }
            }
        });
    }
}
