use super::IOCTL_BUF_SIZE;
use super::changes::is_wanted;
use super::file_table::{PAGE_BYTES, read_names};
use super::record::{Record, split_answer, time_of_first, u16_at, u64_at, visit_records};
use super::volume::{Disks, Journal, Volume};
use crate::indexer::arena::{FileArena, NO_PARENT, VolumeCursor};
use anyhow::{Result, anyhow, ensure};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};

const ANSWER_BYTES: usize = if cfg!(test) { 4 * 1024 } else { 256 * 1024 };
const MAX_RECORD_BYTES: usize = 1024;
/// Windows writes changes to the file table a few seconds after they happen. Following the
/// journal from this long before the scan makes up for that.
const LOOK_BACK_SECS: u64 = 10 * 60;
const MIN_LOOK_BACK_BYTES: i64 = 1024 * 1024;
/// Windows usually shortens only journals that are longer than this.
const LONG_JOURNAL_BYTES: i64 = 32 * 1024 * 1024;
/// Answers that wait to be sorted into the index.
const MAX_WAITING_ANSWERS: usize = 8;
const WAITING_BYTES: usize = if cfg!(test) { 2 * 1024 } else { 1024 * 1024 };
/// NTFS cannot have more files than fit in 32 bits, and nobody has nearly as many as this.
const MAX_FILES: usize = 1 << 28;
const MAX_NESTED_FOLDERS: usize = 95;
/// Marks for folders that have no entry.
const UNKNOWN: u32 = NO_PARENT;
const EXCLUDED: u32 = NO_PARENT - 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::indexer) enum ScanPace {
    /// Somebody is waiting for the index.
    Full,
    /// There is an index already. Everything else on the computer goes first.
    Background,
}

/// What the thread that reads a volume sends.
enum Part {
    Start(Journal, u64),
    Files(Vec<u8>),
    End(Result<()>),
}

/// Lists every file on every volume.
pub(in crate::indexer) fn scan_disks(
    disks: &dyn Disks,
    stop: &AtomicBool,
    pace: ScanPace,
) -> Result<FileArena> {
    let letters = disks.letters();
    ensure!(!letters.is_empty(), "no fixed NTFS volumes found");
    let mut arena = FileArena::new();
    arena.begin_loading();
    let mut scans: Vec<VolumeScan> = (0..)
        .zip(letters.chars())
        .map(|(id, letter)| VolumeScan::new(id, letter))
        .collect();

    // Windows needs most of the time, so the volumes are read side by side.
    let _slow = (pace == ScanPace::Background).then(BackgroundThread::begin);
    std::thread::scope(|scope| {
        let (sender, parts) = sync_channel(MAX_WAITING_ANSWERS);
        for (at, letter) in letters.chars().enumerate() {
            let sender = sender.clone();
            scope.spawn(move || {
                let _slow = (pace == ScanPace::Background).then(BackgroundThread::begin);
                let send = |part| {
                    let sent = sender.send((at, part));
                    sent.map_err(|_| anyhow!("nobody is listening"))
                };
                let result = disks.open(letter).and_then(|mut volume| {
                    let result = send_names(&mut *volume, &send, stop);
                    if result.is_ok() || stop.load(Ordering::Relaxed) {
                        return result;
                    }
                    // Windows can list the files of every volume, if only with one name each.
                    send(Part::End(result))?;
                    send_files(&mut *volume, &send, stop)
                });
                let _ = send(Part::End(result));
            });
        }
        drop(sender);
        for (at, part) in parts {
            scans[at].take(&mut arena, part);
        }
    });
    ensure!(!stop.load(Ordering::Relaxed), "stopped");
    ensure!(
        !arena.cursors.is_empty(),
        "cannot read any NTFS volume (Administrator privileges required)"
    );
    arena.finish_loading();
    arena.cursors.sort_by_key(|cursor| cursor.volume_id);
    arena.drives = letters;
    arena.scanned_at = unix_seconds();
    Ok(arena)
}

pub(in crate::indexer) fn unix_seconds() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |time| time.as_secs())
}

/// Sends every name of every file, straight from the disk.
fn send_names(
    volume: &mut dyn Volume,
    send: &dyn Fn(Part) -> Result<()>,
    stop: &AtomicBool,
) -> Result<()> {
    let mut journal = volume.journal()?;
    journal.next_usn = a_while_ago(volume, &journal)?;
    send(Part::Start(journal, volume.root_frn()))?;
    let mut names = Vec::with_capacity(ANSWER_BYTES);
    let mut result = Ok(());
    let mut found = |name: Record| {
        name.write_to(&mut names);
        if names.len() + MAX_RECORD_BYTES > ANSWER_BYTES && result.is_ok() {
            let full = std::mem::replace(&mut names, Vec::with_capacity(ANSWER_BYTES));
            result = send(Part::Files(full));
        }
    };
    let spread_out = read_names(volume, stop, &mut found)?;
    let changed = changed_since(volume, &journal)?;
    spread_out.finish(volume, &changed, &mut found)?;
    result?;
    send(Part::Files(names))
}

/// All files that something happened to from this place in the journal on.
fn changed_since(volume: &mut dyn Volume, journal: &Journal) -> Result<HashSet<u64>> {
    let mut changed = HashSet::new();
    let mut from = journal.next_usn;
    let mut buf = vec![0; IOCTL_BUF_SIZE];
    loop {
        let (next, records) = read_journal(volume, journal.id, from, &mut buf)?;
        if records.is_empty() {
            return Ok(changed);
        }
        visit_records(records, |change| {
            changed.insert(change.frn);
        })?;
        from = next as i64;
    }
}

fn read_journal<'b>(
    volume: &mut dyn Volume,
    id: u64,
    from: i64,
    buf: &'b mut [u8],
) -> Result<(u64, &'b [u8])> {
    let answer = volume.read_journal(id, from, u32::MAX, buf);
    split_answer(answer.map_err(|_| anyhow!("cannot read the journal"))?)
}

/// Where to start in the journal, so that nothing is missed that is not on the disk yet.
pub(super) fn a_while_ago(volume: &mut dyn Volume, journal: &Journal) -> Result<i64> {
    // The journal counts the time in steps of 100 ns since 1601.
    let limit = (unix_seconds() + 11_644_473_600 - LOOK_BACK_SECS) * 10_000_000;
    let len = journal.next_usn - journal.first_usn;
    let oldest = match len > LONG_JOURNAL_BYTES {
        // The first part may be dropped before it is read.
        true => journal.first_usn + len / 4,
        false => journal.first_usn,
    };
    let mut buf = vec![0; IOCTL_BUF_SIZE];
    let mut back = MIN_LOOK_BACK_BYTES;
    loop {
        // Every page of the journal starts with a record.
        let from = (journal.next_usn - back).max(oldest) & !(PAGE_BYTES as i64 - 1);
        if from <= oldest {
            return Ok(from.max(journal.first_usn));
        }
        let (_, records) = read_journal(volume, journal.id, from, &mut buf)?;
        if time_of_first(records).is_some_and(|time| time <= limit) {
            return Ok(from);
        }
        back *= 2;
    }
}

/// Sends all files as Windows lists them, each with one of its names.
fn send_files(
    volume: &mut dyn Volume,
    send: &dyn Fn(Part) -> Result<()>,
    stop: &AtomicBool,
) -> Result<()> {
    // Everything that happens from here on is read from the journal afterwards.
    let journal = volume.journal()?;
    send(Part::Start(journal, volume.root_frn()))?;
    let mut from = 0;
    while !stop.load(Ordering::Relaxed) {
        let mut answer = vec![0; ANSWER_BYTES];
        let Some(len) = volume.read_files(from, &mut answer)?.map(<[u8]>::len) else {
            break;
        };
        answer.truncate(len);
        let (next, _) = split_answer(&answer)?;
        if next <= from {
            break;
        }
        from = next;
        answer.drain(..size_of_val(&next));
        send(Part::Files(answer))?;
    }
    Ok(())
}

struct VolumeScan {
    id: u8,
    letter: char,
    root_frn: u64,
    cursor: Option<VolumeCursor>,
    is_damaged: bool,
    /// The folder in each place of the file table.
    folders: Vec<FolderPlace>,
    /// Files and folders that came before the folder they are in.
    waiting_files: WaitingFiles,
    waiting_folders: Vec<WaitingFolder>,
    names_of_folders: String,
    name: String,
}

#[derive(Clone, Copy)]
struct FolderPlace {
    entry: u32,
    /// Tells apart the files that used the same place one after the other.
    use_count: u16,
}

struct WaitingFolder {
    frn: u64,
    parent_frn: u64,
    name: Range<usize>,
}

/// For each file the number of its folder and its name, with the length in front.
///
/// There can be millions, so they are packed closely. They come in pieces, so that none has to be
/// moved for the next ones, and each piece is gone as soon as it was read.
#[derive(Default)]
struct WaitingFiles(Vec<Vec<u8>>);

impl WaitingFiles {
    fn add(&mut self, folder: u64, name: &str) {
        let has_room = |piece: &Vec<u8>| piece.capacity() - piece.len() >= 10 + name.len();
        if !self.0.last().is_some_and(has_room) {
            self.0.push(Vec::with_capacity(WAITING_BYTES));
        }
        let Some(piece) = self.0.last_mut() else {
            return;
        };
        piece.extend(folder.to_le_bytes());
        piece.extend((name.len() as u16).to_le_bytes());
        piece.extend(name.as_bytes());
    }

    fn take_each(self, mut take: impl FnMut(u64, &str)) {
        for piece in self.0 {
            let mut at = 0;
            while let Some((folder, len)) = u64_at(&piece, at).zip(u16_at(&piece, at + 8)) {
                let start = at + 10;
                at = start + usize::from(len);
                let name = std::str::from_utf8(&piece[start..at]);
                take(folder, name.unwrap_or_default());
            }
        }
    }
}

impl VolumeScan {
    fn new(id: usize, letter: char) -> Self {
        Self {
            id: id.min(254) as u8,
            letter,
            root_frn: 0,
            cursor: None,
            is_damaged: false,
            folders: Vec::new(),
            waiting_files: WaitingFiles::default(),
            waiting_folders: Vec::new(),
            names_of_folders: String::new(),
            name: String::new(),
        }
    }

    fn take(&mut self, arena: &mut FileArena, part: Part) {
        match part {
            Part::Start(journal, root_frn) => {
                self.root_frn = root_frn;
                let root = arena.add_root(&self.root(), self.id, Some(root_frn));
                self.set_folder(root_frn, root);
                self.cursor = Some(VolumeCursor {
                    volume_id: self.id,
                    drive_letter: self.letter as u8,
                    journal_id: journal.id,
                    next_usn: journal.next_usn,
                });
            }
            Part::Files(answer) => {
                let read = visit_records(&answer, |file| self.add(arena, file));
                self.is_damaged |= read.is_err();
            }
            Part::End(result) => {
                let cursor = self.cursor.take();
                match cursor.filter(|_| result.is_ok() && !self.is_damaged) {
                    Some(cursor) => {
                        self.add_waiting(arena);
                        arena.cursors.push(cursor);
                    }
                    None => {
                        arena.remove_by_path(&self.root());
                        arena.roots.retain(|root| *root != self.root());
                    }
                }
                *self = Self::new(self.id.into(), self.letter);
            }
        }
    }

    fn root(&self) -> String {
        format!("{}:\\", self.letter)
    }

    fn folder(&self, frn: u64) -> u32 {
        let folder = self.folders.get(place(frn));
        let folder = folder.filter(|folder| folder.use_count == use_count(frn));
        folder.map_or(UNKNOWN, |folder| folder.entry)
    }

    fn set_folder(&mut self, frn: u64, entry: u32) {
        let place = place(frn);
        if place >= MAX_FILES {
            return;
        }
        if self.folders.len() <= place {
            let nothing = FolderPlace {
                entry: UNKNOWN,
                use_count: 0,
            };
            self.folders.resize(place + 1, nothing);
        }
        self.folders[place] = FolderPlace {
            entry,
            use_count: use_count(frn),
        };
    }

    fn add(&mut self, arena: &mut FileArena, file: Record) {
        let is_dir = file.is_dir();
        let folder = self.folder(file.parent_frn);
        if file.frn == self.root_frn || (folder == EXCLUDED && !is_dir) {
            return;
        }
        file.name_into(&mut self.name);
        if folder == EXCLUDED || !is_wanted(&self.name, file.attributes, is_dir) {
            if is_dir {
                self.set_folder(file.frn, EXCLUDED);
            }
        } else if folder != UNKNOWN {
            let entry = arena.add_ntfs_node(folder, &self.name, is_dir, self.id, file.frn);
            if is_dir {
                self.set_folder(file.frn, entry);
            }
        } else if is_dir {
            let start = self.names_of_folders.len();
            self.names_of_folders.push_str(&self.name);
            self.waiting_folders.push(WaitingFolder {
                frn: file.frn,
                parent_frn: file.parent_frn,
                name: start..self.names_of_folders.len(),
            });
        } else {
            self.waiting_files.add(file.parent_frn, &self.name);
        }
    }

    /// Adds what had to wait, now that all folders are known.
    fn add_waiting(&mut self, arena: &mut FileArena) {
        let folders = std::mem::take(&mut self.waiting_folders);
        let by_number: HashMap<u64, &WaitingFolder> =
            folders.iter().map(|folder| (folder.frn, folder)).collect();
        let mut above = Vec::new();
        for folder in &folders {
            if self.folder(folder.frn) != UNKNOWN {
                continue;
            }
            // Climb to a folder that has an entry, then add the ones in between from the top.
            above.clear();
            let mut next = folder;
            let mut entry = loop {
                above.push(next);
                let entry = self.folder(next.parent_frn);
                if entry != UNKNOWN {
                    break entry;
                }
                match by_number.get(&next.parent_frn) {
                    Some(parent) if above.len() < MAX_NESTED_FOLDERS => next = parent,
                    _ => break EXCLUDED,
                }
            };
            for folder in above.iter().rev() {
                if entry < EXCLUDED {
                    let name = &self.names_of_folders[folder.name.clone()];
                    entry = arena.add_ntfs_node(entry, name, true, self.id, folder.frn);
                }
                self.set_folder(folder.frn, entry.min(EXCLUDED));
            }
        }
        std::mem::take(&mut self.waiting_files).take_each(|folder, name| {
            let folder = self.folder(folder);
            if folder < EXCLUDED {
                // Only folders are looked up by their number.
                arena.add_ntfs_node(folder, name, false, self.id, 0);
            }
        });
    }
}

/// The lower 48 bits number the places of the file table.
fn place(frn: u64) -> usize {
    (frn & 0xFFFF_FFFF_FFFF) as usize
}

fn use_count(frn: u64) -> u16 {
    (frn >> 48) as u16
}

/// Lets everything else go first, on this thread and for the disk.
struct BackgroundThread;

impl BackgroundThread {
    fn begin() -> Self {
        // SAFETY: The pseudo handle of this thread is always valid.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        Self
    }
}

impl Drop for BackgroundThread {
    fn drop(&mut self) {
        // SAFETY: As above.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
    }
}
