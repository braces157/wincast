use super::changes::{REASONS, is_wanted};
use super::file_table::{SpreadOut, State, TableLayout, restore};
use super::journal::{Follower, JournalLost, backlog, skip_lost};
use super::record::visit_records;
use super::scan::{ScanPace, a_while_ago, scan_disks, unix_seconds};
use super::volume::{Disks, FolderEntry, Journal, ReadError, Volume};
use crate::indexer::arena::FileArena;
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::Ioctl::{
    USN_REASON_CLOSE, USN_REASON_DATA_EXTEND, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_HARD_LINK_CHANGE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};

pub(in crate::indexer) const ROOT: u64 = 0x0005_0000_0000_0005;
/// Where Windows puts deleted files that are still open.
const DELETED: u64 = 0x0001_0000_0000_001D;
const DIR: u32 = FILE_ATTRIBUTE_DIRECTORY.0;

fn record(frn: u64, parent_frn: u64, usn: i64, reason: u32, attrs: u32, name: &str) -> Vec<u8> {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let len = (60 + name.len()).next_multiple_of(8);
    let mut buf = vec![0u8; len];
    buf[0..4].copy_from_slice(&(len as u32).to_le_bytes());
    buf[4..6].copy_from_slice(&2u16.to_le_bytes());
    buf[8..16].copy_from_slice(&frn.to_le_bytes());
    buf[16..24].copy_from_slice(&parent_frn.to_le_bytes());
    buf[24..32].copy_from_slice(&usn.to_le_bytes());
    buf[40..44].copy_from_slice(&reason.to_le_bytes());
    buf[52..56].copy_from_slice(&attrs.to_le_bytes());
    buf[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
    buf[58..60].copy_from_slice(&60u16.to_le_bytes());
    buf[60..60 + name.len()].copy_from_slice(&name);
    buf
}

struct File {
    /// The folder and the name, for each of its names. Only files have more than one.
    names: Vec<(u64, String)>,
    attributes: u32,
}

/// Marks a file with several names as removed from one of them, or added to it.
const LINK: u32 = USN_REASON_HARD_LINK_CHANGE;
const RECORD_BYTES: usize = 1_024;
/// Files with more than two names have the rest in a second record, this many places further on.
const SECOND_RECORD: usize = 1_000;
/// The two parts of the file table are not next to each other.
const TABLE_PARTS: [Range<u64>; 2] = [
    0x80_0000..0x80_0000 + 80 * 1_024,
    0x40_0000..0x40_0000 + 1_920 * 1_024,
];

type Change = Box<dyn FnMut(&mut Disk) + Send>;

/// A small volume that writes its journal and its file table the way Windows does.
pub(in crate::indexer) struct Disk {
    files: BTreeMap<u64, File>,
    uses_of_place: Vec<u64>,
    journal: Vec<(i64, u32, Vec<u8>)>,
    pub(in crate::indexer) journal_id: u64,
    next_usn: i64,
    minutes_ago: u64,
    /// The file table as it is on the disk, and the pages of it that are behind.
    table: Vec<u8>,
    behind: BTreeSet<usize>,
    can_read_table: bool,
    table_parts: [Range<u64>; 2],
    reads: usize,
    /// How many names were looked up since the journal was read, and the most of them so far.
    lookups: (usize, usize),
    /// Changes the disk while it is read.
    on_read: Option<Change>,
    pub(in crate::indexer) is_broken: bool,
    pub(in crate::indexer) is_unplugged: bool,
}

impl Disk {
    fn new() -> Self {
        let mut disk = Self {
            files: BTreeMap::new(),
            uses_of_place: vec![0; 40],
            journal: Vec::new(),
            journal_id: 7,
            next_usn: 1_000,
            minutes_ago: 0,
            table: vec![0; 2_000 * RECORD_BYTES],
            behind: BTreeSet::new(),
            can_read_table: true,
            table_parts: TABLE_PARTS,
            reads: 0,
            lookups: (0, 0),
            on_read: None,
            is_broken: false,
            is_unplugged: false,
        };
        let hidden = DIR | FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
        let extend = 0x000B_0000_0000_000B;
        for (frn, folder, name) in [
            (ROOT, ROOT, "."),
            (extend, ROOT, "$Extend"),
            (DELETED, extend, "$Deleted"),
        ] {
            let record = table_record(frn, 0, hidden, &[(folder, name.into())], false);
            let at = frn as u32 as usize * RECORD_BYTES;
            disk.table[at..at + RECORD_BYTES].copy_from_slice(&record);
        }
        disk
    }

    fn log(&mut self, frn: u64, (folder, name): (u64, &str), reasons: &[u32]) {
        let attributes = self.files[&frn].attributes;
        let time = (unix_seconds() + 11_644_473_600 - self.minutes_ago * 60) * 10_000_000;
        for &reason in reasons {
            let mut record = record(frn, folder, self.next_usn, reason, attributes, name);
            record[32..40].copy_from_slice(&time.to_le_bytes());
            let usn = self.next_usn;
            self.next_usn += record.len() as i64;
            self.journal.push((usn, reason, record));
        }
        let place = frn as u32 as usize;
        self.behind.extend([place / 4, (place + SECOND_RECORD) / 4]);
    }

    /// `seed` decides which place of the file table is used, so that folders do not always come
    /// before what is in them.
    pub(in crate::indexer) fn create(
        &mut self,
        folder: u64,
        name: &str,
        attributes: u32,
        seed: usize,
    ) -> u64 {
        let is_free = |place: &usize| {
            let in_use = |frn: &u64| *frn as u32 as usize == *place;
            !self.files.keys().any(in_use)
        };
        let count = self.uses_of_place.len();
        let place = (0..count).map(|at| 40 + (seed + at) % count).find(is_free);
        let place = place.unwrap_or(40 + count);
        assert!(place < SECOND_RECORD, "too many files for a small volume");
        if place >= 40 + count {
            self.uses_of_place.resize(count * 2, 0);
        }
        self.uses_of_place[place - 40] += 1;
        let frn = self.uses_of_place[place - 40] << 48 | place as u64;
        let names = vec![(folder, name.to_owned())];
        self.files.insert(frn, File { names, attributes });
        let create = USN_REASON_FILE_CREATE;
        self.log(frn, (folder, name), &[create, create | USN_REASON_CLOSE]);
        if attributes & DIR == 0 {
            let extend = create | USN_REASON_DATA_EXTEND;
            self.log(frn, (folder, name), &[extend, extend | USN_REASON_CLOSE]);
        }
        frn
    }

    fn rename(&mut self, (frn, at): (u64, usize), folder: u64, name: &str) {
        let names = &mut self.files.get_mut(&frn).unwrap().names;
        let old = std::mem::replace(&mut names[at], (folder, name.to_owned()));
        self.log(frn, (old.0, &old.1), &[USN_REASON_RENAME_OLD_NAME]);
        let new = USN_REASON_RENAME_NEW_NAME;
        self.log(frn, (folder, name), &[new, new | USN_REASON_CLOSE]);
    }

    /// Gives a file another name.
    fn link(&mut self, frn: u64, folder: u64, name: &str) {
        let file = self.files.get_mut(&frn).unwrap();
        file.names.push((folder, name.to_owned()));
        self.log(frn, (folder, name), &[LINK, LINK | USN_REASON_CLOSE]);
    }

    /// Deletes one name, and the file with its last one.
    fn unlink(&mut self, (frn, at): (u64, usize)) {
        let names = &mut self.files.get_mut(&frn).unwrap().names;
        if names.len() == 1 {
            return self.delete(frn);
        }
        let (folder, name) = names.remove(at);
        self.log(frn, (folder, &name), &[LINK, LINK | USN_REASON_CLOSE]);
    }

    pub(in crate::indexer) fn delete(&mut self, frn: u64) {
        while let Some(&inside) = self.inside(frn).first() {
            self.unlink(inside);
        }
        while self.files[&frn].names.len() > 1 {
            self.unlink((frn, 0));
        }
        let mut last = USN_REASON_FILE_DELETE | USN_REASON_CLOSE;
        if self.next_usn % 3 == 0 {
            self.rename((frn, 0), DELETED, &format!("{frn:032X}"));
            last |= USN_REASON_RENAME_NEW_NAME;
        }
        let (folder, name) = self.files[&frn].names[0].clone();
        self.log(frn, (folder, &name), &[last]);
        self.files.remove(&frn);
    }

    /// Drops what is in the journal, as Windows does with the oldest part.
    pub(in crate::indexer) fn forget_journal(&mut self) {
        self.write_table(|_| true);
        self.journal.clear();
    }

    /// Something that does not matter here fills this much of the journal.
    pub(in crate::indexer) fn write_elsewhere(&mut self, bytes: i64) {
        self.next_usn += bytes;
    }

    /// Brings some of the pages that are behind up to date on the disk.
    fn write_table(&mut self, mut is_time: impl FnMut(usize) -> bool) {
        for page in std::mem::take(&mut self.behind) {
            if !is_time(page) {
                self.behind.insert(page);
                continue;
            }
            for place in page * 4..page * 4 + 4 {
                let is_here = |frn: &u64| *frn as u32 as usize == place % SECOND_RECORD;
                let file = self.files.iter().find(|(frn, _)| is_here(frn));
                let record = file.and_then(|(&frn, file)| {
                    let (first, more) = file.names.split_at(file.names.len().min(2));
                    let attributes = file.attributes;
                    match place < SECOND_RECORD {
                        true => Some(table_record(frn, 0, attributes, first, !more.is_empty())),
                        false if more.is_empty() => None,
                        false => Some(table_record(place as u64 | 1 << 48, frn, 0, more, false)),
                    }
                });
                let old = &mut self.table[place * RECORD_BYTES..][..RECORD_BYTES];
                match record {
                    Some(record) => old.copy_from_slice(&record),
                    // What was there stays, but it does not count any more.
                    None => old[22] &= !1,
                }
            }
        }
    }

    /// The files in a folder, and which of their names is there.
    fn inside(&self, folder: u64) -> Vec<(u64, usize)> {
        let names = self.names().filter(|(_, (other, _))| *other == folder);
        names.map(|(file, _)| file).collect()
    }

    fn names(&self) -> impl Iterator<Item = ((u64, usize), &(u64, String))> {
        self.files.iter().flat_map(|(&frn, file)| {
            let names = file.names.iter().enumerate();
            names.map(move |(at, name)| ((frn, at), name))
        })
    }

    /// The path of a file, if everything on the way there is indexed.
    fn path(&self, (frn, at): (u64, usize)) -> Option<String> {
        if frn == ROOT {
            return Some("C:".into());
        }
        let file = self.files.get(&frn)?;
        let (folder, name) = &file.names[at];
        let folder = self.path((*folder, 0))?;
        let is_dir = file.attributes & DIR != 0;
        is_wanted(name, file.attributes, is_dir).then(|| format!(r"{folder}\{name}"))
    }

    pub(in crate::indexer) fn paths(&self) -> BTreeSet<String> {
        self.names()
            .filter_map(|(file, _)| self.path(file))
            .collect()
    }
}

/// A record of the file table as it is on the disk. `owner` is the file that a second record
/// belongs to.
fn table_record(
    frn: u64,
    owner: u64,
    attributes: u32,
    names: &[(u64, String)],
    has_second: bool,
) -> Vec<u8> {
    let mut parts = Vec::new();
    let mut add = |kind: u32, value: &[u8]| {
        let len = (24 + value.len()).next_multiple_of(8);
        let start = parts.len();
        parts.resize(start + len, 0);
        let part: &mut [u8] = &mut parts[start..];
        part[..4].copy_from_slice(&kind.to_le_bytes());
        part[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        part[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        part[20..22].copy_from_slice(&24u16.to_le_bytes());
        part[24..24 + value.len()].copy_from_slice(value);
    };
    if owner == 0 {
        let mut value = [0; 72];
        value[32..36].copy_from_slice(&(attributes & !DIR).to_le_bytes());
        add(0x10, &value);
    }
    if has_second {
        add(0x20, &[0; 32]);
    }
    for (folder, name) in names {
        let mut add_name = |name: &str, kind: u8| {
            let mut value = vec![0; 66];
            value[..8].copy_from_slice(&folder.to_le_bytes());
            value[64] = name.encode_utf16().count() as u8;
            value[65] = kind;
            value.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
            add(0x30, &value);
        };
        if name.len() > 4 {
            add_name("SHORT~1", 2);
        }
        add_name(name, 1);
    }
    add(0x80, b"the content of a small file");
    parts.extend([0xFF; 8]);

    let mut record = vec![0; RECORD_BYTES];
    record[..4].copy_from_slice(b"FILE");
    record[4..6].copy_from_slice(&48u16.to_le_bytes());
    record[6..8].copy_from_slice(&3u16.to_le_bytes());
    record[16..18].copy_from_slice(&((frn >> 48) as u16).to_le_bytes());
    record[20..22].copy_from_slice(&56u16.to_le_bytes());
    record[22] = 1 | if attributes & DIR != 0 { 2 } else { 0 };
    record[32..40].copy_from_slice(&owner.to_le_bytes());
    record[56..56 + parts.len()].copy_from_slice(&parts);
    // The ends of both halves move to the front, and a mark takes their place.
    let mark = [frn as u8 | 1, 0xA5];
    record[48..50].copy_from_slice(&mark);
    for (half, end) in [(50, 510), (52, 1_022)] {
        let kept = [record[end], record[end + 1]];
        record[half..half + 2].copy_from_slice(&kept);
        record[end..end + 2].copy_from_slice(&mark);
    }
    record
}

#[derive(Clone)]
pub(in crate::indexer) struct Fake(Arc<Mutex<Disk>>);

impl Fake {
    pub(in crate::indexer) fn new() -> Self {
        Self(Arc::new(Mutex::new(Disk::new())))
    }

    pub(in crate::indexer) fn disk(&self) -> MutexGuard<'_, Disk> {
        self.0.lock().unwrap()
    }
}

pub(in crate::indexer) struct FakeDisks(pub(in crate::indexer) Vec<(char, Fake)>);

impl FakeDisks {
    fn plugged_in(&self) -> impl Iterator<Item = &(char, Fake)> {
        self.0.iter().filter(|(_, fake)| !fake.disk().is_unplugged)
    }
}

impl Disks for FakeDisks {
    fn letters(&self) -> String {
        self.plugged_in().map(|(letter, _)| letter).collect()
    }

    fn fingerprint(&self) -> u32 {
        self.plugged_in().fold(0, |mask, (letter, _)| {
            mask | 1 << (*letter as u32 - 'A' as u32)
        })
    }

    fn open(&self, letter: char) -> Result<Box<dyn Volume>> {
        let disk = self.plugged_in().find(|(other, _)| *other == letter);
        Ok(Box::new(disk.context("no such drive")?.1.clone()))
    }
}

fn answer(buf: &mut [u8], next: u64, len: usize) -> &[u8] {
    buf[..8].copy_from_slice(&next.to_le_bytes());
    &buf[..len]
}

impl Volume for Fake {
    fn root_frn(&mut self) -> u64 {
        ROOT
    }

    fn journal(&mut self) -> Result<Journal> {
        let disk = self.disk();
        if disk.is_broken {
            bail!("unplugged");
        }
        Ok(Journal {
            id: disk.journal_id,
            first_usn: disk.journal.first().map_or(disk.next_usn, |first| first.0),
            next_usn: disk.next_usn,
        })
    }

    fn read_journal<'b>(
        &mut self,
        journal_id: u64,
        from: i64,
        reasons: u32,
        buf: &'b mut [u8],
    ) -> Result<&'b [u8], ReadError> {
        let first = self.journal().map_err(|_| ReadError::Failed)?.first_usn;
        let mut disk = self.disk();
        disk.lookups.0 = 0;
        if journal_id != disk.journal_id || from < first {
            return Err(ReadError::Lost);
        }
        let (mut len, mut next) = (8, disk.next_usn);
        let start = disk.journal.partition_point(|(usn, ..)| *usn < from);
        for (usn, reason, record) in &disk.journal[start..] {
            if reason & reasons == 0 {
                continue;
            }
            // Only a few at a time, so that a rename is sometimes cut in half.
            if len + record.len() > 700 {
                next = *usn;
                break;
            }
            buf[len..len + record.len()].copy_from_slice(record);
            len += record.len();
        }
        Ok(answer(buf, next as u64, len))
    }

    fn read_files<'b>(&mut self, from: u64, buf: &'b mut [u8]) -> Result<Option<&'b [u8]>> {
        let mut disk = self.disk();
        if disk.is_broken {
            bail!("unplugged");
        }
        let mut files: Vec<_> = disk.files.iter().collect();
        files.sort_by_key(|(frn, _)| **frn as u32);
        files.retain(|(frn, _)| u64::from(**frn as u32) >= from);
        if files.is_empty() {
            return Ok(None);
        }
        let mut len = 8;
        let mut next = u64::from(*files[files.len() - 1].0 as u32) + 1;
        for (at, (frn, file)) in files.into_iter().enumerate() {
            if at == 10 {
                next = u64::from(*frn as u32);
                break;
            }
            let (folder, name) = &file.names[0];
            let record = record(*frn, *folder, 1, 0, file.attributes, name);
            buf[len..len + record.len()].copy_from_slice(&record);
            len += record.len();
        }
        if let Some(mut change) = disk.on_read.take() {
            change(&mut disk);
            disk.on_read = Some(change);
        }
        Ok(Some(answer(buf, next, len)))
    }

    fn table_layout(&mut self) -> Result<TableLayout> {
        let disk = self.disk();
        if disk.is_broken || !disk.can_read_table {
            bail!("no access");
        }
        Ok(TableLayout {
            record_bytes: RECORD_BYTES,
            parts: disk.table_parts.clone().into(),
        })
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> Result<()> {
        let mut disk = self.disk();
        if disk.is_broken {
            bail!("unplugged");
        }
        let [first, second] = TABLE_PARTS;
        let at = match first.contains(&at) {
            true => at - first.start,
            false => at - second.start + (first.end - first.start),
        };
        buf.copy_from_slice(&disk.table[at as usize..at as usize + buf.len()]);
        disk.reads += 1;
        if disk.reads.is_multiple_of(5) {
            // Half of a record is new and the other half is not.
            let (records, _) = buf.as_chunks_mut::<RECORD_BYTES>();
            if let Some(record) = records
                .iter_mut()
                .find(|record| record.starts_with(b"FILE"))
            {
                record[510] ^= 0x40;
            }
        }
        if let Some(mut change) = disk.on_read.take() {
            change(&mut disk);
            disk.on_read = Some(change);
        }
        Ok(())
    }

    fn names_of(&mut self, frn: u64) -> Result<Vec<(u64, Vec<u8>)>> {
        let disk = self.disk();
        let names = &disk.files.get(&frn).context("no such file")?.names;
        let raw = |name: &str| name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        Ok(names.iter().map(|(at, name)| (*at, raw(name))).collect())
    }

    fn is_file(&mut self, folder: u64, name: &str) -> bool {
        let mut disk = self.disk();
        disk.lookups.0 += 1;
        disk.lookups.1 = disk.lookups.1.max(disk.lookups.0);
        let is_it = |((frn, _), (other, there)): ((u64, usize), &(u64, String))| {
            *other == folder
                && there.to_lowercase() == name.to_lowercase()
                && disk.files[&frn].attributes & DIR == 0
        };
        disk.names().any(is_it)
    }

    fn read_folder(&mut self, frn: u64) -> Result<Vec<FolderEntry>> {
        let disk = self.disk();
        let entries = disk.inside(frn).into_iter().map(|(frn, at)| FolderEntry {
            frn,
            attributes: disk.files[&frn].attributes,
            name: disk.files[&frn].names[at].1.clone(),
        });
        Ok(entries.collect())
    }
}

fn scan(disks: &FakeDisks) -> Result<FileArena> {
    scan_disks(disks, &AtomicBool::new(false), ScanPace::Full)
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

pub(in crate::indexer) fn paths(arena: &FileArena) -> BTreeSet<String> {
    // No name can contain a `|`, so this finds everything.
    let hits = arena.search("!|", 100_000, || false);
    let paths = hits.iter().map(|hit| hit.path.clone());
    let paths: BTreeSet<_> = paths.filter(|path| path.len() > 3).collect();
    assert_eq!(
        paths.len() + arena.roots.len(),
        hits.len(),
        "something is there twice"
    );
    assert_eq!(arena.alive_count(), hits.len());
    arena.check_depths();
    paths
}

fn random(seed: u64) -> impl FnMut(usize) -> usize {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    move |below| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 8) as usize % below
    }
}

/// Does something that programs do all the time.
fn change(disk: &mut Disk, random: &mut impl FnMut(usize) -> usize) {
    const NAMES: [&str; 14] = [
        "a",
        "b",
        "A",
        "c.txt",
        "C.TXT",
        "d.rs",
        "Été",
        "node_modules",
        "target",
        "$x",
        ".git",
        "e",
        "f.tmp",
        "ß",
    ];
    let all: Vec<(u64, usize)> = disk.names().map(|(file, _)| file).collect();
    let is_dir = |disk: &Disk, frn: u64| disk.files[&frn].attributes & DIR != 0;
    let folders = all.iter().map(|(frn, _)| *frn);
    let mut folders: Vec<u64> = folders.filter(|&frn| is_dir(disk, frn)).collect();
    folders.push(ROOT);
    let folder = folders[random(folders.len())];
    let name = NAMES[random(NAMES.len())];
    let there = |disk: &Disk, folder: u64, name: &str| {
        let is_it = |(frn, at): &(u64, usize)| {
            disk.files[frn].names[*at].1.to_lowercase() == name.to_lowercase()
        };
        disk.inside(folder).into_iter().find(is_it)
    };
    match random(16) {
        0..=4 if there(disk, folder, name).is_none() => {
            let attributes = match random(8) {
                0..=2 => DIR,
                3 => FILE_ATTRIBUTE_SYSTEM.0,
                4 => FILE_ATTRIBUTE_HIDDEN.0,
                5 => FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0,
                _ => 0,
            };
            disk.create(folder, name, attributes, random(1_000));
        }
        // A temporary file that is gone a moment later.
        5 if there(disk, folder, "tmp1").is_none() => {
            let file = disk.create(folder, "tmp1", 0, random(1_000));
            disk.delete(file);
        }
        // Saving: a new file takes the place of the old one.
        6 if there(disk, folder, "tmp2").is_none() => {
            let file = disk.create(folder, "tmp2", 0, random(1_000));
            match there(disk, folder, name) {
                Some((old, _)) if is_dir(disk, old) => disk.delete(file),
                old => {
                    old.into_iter().for_each(|old| disk.unlink(old));
                    disk.rename((file, 0), folder, name);
                }
            }
        }
        7 | 8 if !all.is_empty() => {
            let file = all[random(all.len())];
            let mut above = folder;
            while above != ROOT && above != file.0 {
                above = disk.files[&above].names[0].0;
            }
            let free = there(disk, folder, name).is_none_or(|other| other == file);
            if above != file.0 && free {
                disk.rename(file, folder, name);
            }
        }
        9 if !all.is_empty() => disk.unlink(all[random(all.len())]),
        10..=12 if !all.is_empty() => {
            let (frn, _) = all[random(all.len())];
            let has_room = disk.files[&frn].names.len() < 5;
            if !is_dir(disk, frn) && has_room && there(disk, folder, name).is_none() {
                disk.link(frn, folder, name);
            }
        }
        _ => {}
    }
    // Windows writes the file table whenever it likes.
    if random(4) == 0 {
        disk.write_table(|_| random(3) == 0);
    }
}

/// Whatever happens on the disk, the index ends up with the same files.
#[test]
fn random_changes_are_followed_exactly() {
    for seed in 1..=60 {
        let mut random = random(seed);
        let fake = Fake::new();
        for _ in 0..random(200) {
            change(&mut fake.disk(), &mut random);
        }
        // The journal does not reach back forever, but it has everything that is not on the disk.
        if random(2) == 0 {
            fake.disk().forget_journal();
        }
        for _ in 0..random(60) {
            change(&mut fake.disk(), &mut random);
        }
        // Files come and go while the volume is read.
        let mut during = self::random(seed + 1_000);
        fake.disk().on_read = Some(Box::new(move |disk| {
            for _ in 0..during(4) {
                change(disk, &mut during);
            }
        }));
        let disks = FakeDisks(vec![('C', fake.clone())]);
        let mut arena = scan(&disks).unwrap();
        fake.disk().on_read = None;
        let mut follower = Follower::default();
        let file =
            std::env::temp_dir().join(format!("wincast-follow-{}-{seed}.bin", std::process::id()));
        for step in 0..40 {
            if step % 3 == 0 {
                // Without any time left, each call still does a part of the work.
                while !follower
                    .catch_up(&mut arena, &disks, Instant::now())
                    .unwrap()
                {}
            } else {
                assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
            }
            assert_eq!(backlog(&arena, &disks).unwrap(), 0);
            assert_eq!(
                paths(&arena),
                fake.disk().paths(),
                "seed {seed} step {step}"
            );
            match random(8) {
                0 => arena.compact(),
                1 => {
                    let saved = arena.write_beside(&file).unwrap();
                    arena = FileArena::new();
                    saved.put_in_place().unwrap();
                    arena = FileArena::use_snapshot(&file).unwrap_or(arena);
                    assert!(arena.is_in_file());
                }
                _ => {}
            }
            for _ in 0..random(30) {
                change(&mut fake.disk(), &mut random);
            }
            assert!(backlog(&arena, &disks).is_ok());
        }
        drop(arena);
        let _ = std::fs::remove_file(file);
    }
}

#[test]
fn a_folder_that_comes_from_an_excluded_place_brings_its_contents() {
    let fake = Fake::new();
    let temp = fake.disk().create(ROOT, "GPUCache", DIR, 0);
    let disks = FakeDisks(vec![('C', fake.clone())]);
    let mut arena = scan(&disks).unwrap();
    let mut follower = Follower::default();
    let unpacked = fake.disk().create(temp, "unpacked", DIR, 0);
    let inner = fake.disk().create(unpacked, "inner", DIR, 0);
    let modules = fake.disk().create(unpacked, "node_modules", DIR, 0);
    for (folder, name) in [
        (inner, "deep.txt"),
        (modules, "no.js"),
        (unpacked, "readme"),
    ] {
        fake.disk().create(folder, name, 0, 0);
    }
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert!(paths(&arena).is_empty());
    fake.disk().rename((unpacked, 0), ROOT, "Program");
    let mut steps = 0;
    while !follower
        .catch_up(&mut arena, &disks, Instant::now())
        .unwrap()
    {
        steps += 1;
    }
    assert!(steps > 0 && !follower.has_unread_folders());
    let program = [
        r"C:\Program",
        r"C:\Program\inner",
        r"C:\Program\inner\deep.txt",
        r"C:\Program\readme",
    ];
    assert_eq!(paths(&arena), program.map(String::from).into());
    // Its number is known now, so the next move is a single change.
    fake.disk().rename((unpacked, 0), ROOT, "Moved");
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert_eq!(paths(&arena), fake.disk().paths());
    fake.disk().rename((unpacked, 0), temp, "unpacked");
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert!(paths(&arena).is_empty());
}

#[test]
fn a_folder_can_move_into_one_that_just_left_it() {
    let fake = Fake::new();
    let temp = fake.disk().create(ROOT, "GPUCache", DIR, 0);
    let outer = fake.disk().create(ROOT, "outer", DIR, 0);
    let inner = fake.disk().create(outer, "inner", DIR, 0);
    let deep = fake.disk().create(inner, "deep", DIR, 0);
    fake.disk().create(outer, "file", 0, 0);
    let disks = FakeDisks(vec![('C', fake.clone())]);
    let mut arena = scan(&disks).unwrap();
    let mut follower = Follower::default();
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert_eq!(paths(&arena).len(), 4);
    fake.disk().rename((inner, 0), temp, "inner");
    fake.disk().rename((outer, 0), deep, "outer");
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert!(paths(&arena).is_empty());
    fake.disk().rename((inner, 0), ROOT, "inner");
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    let all = [
        r"C:\inner",
        r"C:\inner\deep",
        r"C:\inner\deep\outer",
        r"C:\inner\deep\outer\file",
    ];
    assert_eq!(paths(&arena), all.map(String::from).into());
}

/// A file with many names has more than one record, but only the first has its attributes.
#[test]
fn all_names_of_a_file_are_found_or_none() {
    let fake = Fake::new();
    let folder = fake.disk().create(ROOT, "folder", DIR, 0);
    let protected = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
    for (name, attributes) in [("file", 0), ("system file", protected)] {
        let file = fake.disk().create(folder, name, attributes, 0);
        for number in 1..=4 {
            fake.disk().link(file, ROOT, &format!("{name} {number}"));
        }
    }
    // Nothing is known about them but what is on the disk.
    fake.disk().forget_journal();
    let arena = scan(&FakeDisks(vec![('C', fake.clone())])).unwrap();
    assert_eq!(paths(&arena), fake.disk().paths());
    assert_eq!(paths(&arena).len(), 6);
}

/// New files often get a place before that of their folder, because places are used again.
#[test]
fn many_files_can_wait_for_their_folder() {
    let fake = Fake::new();
    let folder = fake.disk().create(ROOT, "folder", DIR, 39);
    for number in 0..39 {
        let name = format!("{number} {}", "long name".repeat(9));
        let file = fake.disk().create(folder, &name, 0, 0);
        assert!((file as u32) < folder as u32);
    }
    fake.disk().forget_journal();
    let arena = scan(&FakeDisks(vec![('C', fake.clone())])).unwrap();
    assert_eq!(paths(&arena), fake.disk().paths());
    assert_eq!(paths(&arena).len(), 40);
}

#[test]
fn files_do_not_end_up_in_a_folder_that_took_the_place_of_theirs() {
    let fake = Fake::new();
    let old = fake.disk().create(ROOT, "old", DIR, 0);
    let file = fake.disk().create(old, "file", 0, 20);
    fake.disk().write_table(|_| true);
    fake.disk().delete(file);
    fake.disk().delete(old);
    let new = fake.disk().create(ROOT, "new", DIR, 0);
    assert_eq!(new as u32, old as u32);
    // The disk already has the new folder, and still the file.
    fake.disk()
        .write_table(|page| page == new as u32 as usize / 4);
    let disks = FakeDisks(vec![('C', fake.clone())]);
    let mut arena = scan(&disks).unwrap();
    let is_done = Follower::default().catch_up(&mut arena, &disks, later());
    assert!(is_done.unwrap());
    assert_eq!(paths(&arena), [r"C:\new".to_owned()].into());
}

/// Each name that is added has to be looked up. A search does not wait for thousands of them.
#[test]
fn names_are_looked_up_a_few_at_a_time() {
    let fake = Fake::new();
    let disks = FakeDisks(vec![('C', fake.clone())]);
    let mut arena = scan(&disks).unwrap();
    let file = fake.disk().create(ROOT, "file", 0, 0);
    for number in 0..1_000 {
        fake.disk().link(file, ROOT, &format!("name {number}"));
    }
    let is_done = Follower::default().catch_up(&mut arena, &disks, later());
    assert!(is_done.unwrap());
    assert_eq!(paths(&arena).len(), 1_001);
    assert!((100..=500).contains(&fake.disk().lookups.1));
}

/// Most programs save like that, so the disk can have both files for a moment.
#[test]
fn a_file_that_takes_the_place_of_another_is_there_once() {
    for is_deleted in [false, true] {
        let fake = Fake::new();
        let old = fake.disk().create(ROOT, "saved", 0, 0);
        fake.disk().write_table(|_| true);
        fake.disk().delete(old);
        let new = fake.disk().create(ROOT, "Saved", 0, 20);
        fake.disk()
            .write_table(|page| page == new as u32 as usize / 4);
        if is_deleted {
            fake.disk().delete(new);
        }
        let disks = FakeDisks(vec![('C', fake.clone())]);
        let mut arena = scan(&disks).unwrap();
        assert_eq!(arena.alive_count(), 3);
        let is_done = Follower::default().catch_up(&mut arena, &disks, later());
        assert!(is_done.unwrap());
        assert_eq!(paths(&arena), fake.disk().paths());
    }
}

#[test]
fn a_journal_that_is_lost_or_damaged_asks_for_a_new_scan() {
    let fake = Fake::new();
    fake.disk().create(ROOT, "a", 0, 0);
    fake.disk().write_table(|_| true);
    let disks = FakeDisks(vec![('C', fake.clone())]);
    let mut arena = scan(&disks).unwrap();
    let mut follower = Follower::default();
    fake.disk().create(ROOT, "b", 0, 0);
    let mut lost = |arena: &mut FileArena| {
        let is_noticed = backlog(arena, &disks).is_err();
        assert!(matches!(
            follower.catch_up(arena, &disks, later()),
            Err(JournalLost)
        ));
        assert_eq!(paths(arena), [r"C:\a".to_owned()].into());
        is_noticed
    };
    fake.disk().journal_id = 8;
    assert!(lost(&mut arena));
    fake.disk().journal_id = 7;
    let last = fake.disk().journal.len() - 1;
    let good = fake.disk().journal[last].2[4];
    fake.disk().journal[last].2[4] = 9;
    assert!(!lost(&mut arena));
    fake.disk().journal[last].2[4] = good;
    let journal = std::mem::take(&mut fake.disk().journal);
    assert!(lost(&mut arena));
    skip_lost(&mut arena, &disks);
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert_eq!(paths(&arena), [r"C:\a".to_owned()].into());
    fake.disk().create(ROOT, "c", 0, 0);
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert_eq!(paths(&arena), [r"C:\a", r"C:\c"].map(String::from).into());
    fake.disk().journal = journal;
    arena.cursors[0].next_usn = 1_000;
    // A drive that is unplugged comes back, and nothing was missed.
    fake.disk().is_broken = true;
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    fake.disk().is_broken = false;
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    assert_eq!(paths(&arena), fake.disk().paths());
}

#[test]
fn what_is_not_on_the_disk_yet_is_found_in_the_journal() {
    const MB: i64 = 1024 * 1024;
    let fake = Fake::new();
    // A new file, and other changes after it that fill this much of the journal.
    let create = |minutes_ago: u64, bytes: i64| {
        let mut disk = fake.disk();
        disk.minutes_ago = minutes_ago;
        let usn = disk.next_usn;
        disk.create(ROOT, &format!("file {usn}"), 0, 0);
        disk.write_elsewhere(bytes);
        usn
    };
    let start = || {
        let mut volume = fake.clone();
        let journal = volume.journal().unwrap();
        a_while_ago(&mut volume, &journal).unwrap()
    };
    let first = create(90, 9 * MB);
    let old = create(30, 5 * MB);
    fake.disk().write_table(|_| true);
    create(9, 2 * MB);
    create(0, 100);
    assert!((first + MB..=old).contains(&start()));
    assert_eq!(start() % 4_096, 0);
    let disks = FakeDisks(vec![('C', fake.clone())]);
    let follow = |mut arena: FileArena| {
        let is_done = Follower::default().catch_up(&mut arena, &disks, later());
        assert!(is_done.unwrap());
        assert_eq!(paths(&arena), fake.disk().paths());
    };
    follow(scan(&disks).unwrap());

    // So much is going on that Windows drops the oldest part in the middle of the scan.
    fake.disk().forget_journal();
    let first = create(0, 9 * MB);
    create(0, 27 * MB);
    create(0, 100);
    assert!((first + 8 * MB..first + 9 * MB + 4_096).contains(&start()));
    fake.disk().write_table(|page| page < 11);
    fake.disk().on_read = Some(Box::new(|disk| {
        let first = disk.next_usn - 28 * MB;
        disk.journal.retain(|(usn, ..)| *usn >= first);
    }));
    follow(scan(&disks).unwrap());

    fake.disk().forget_journal();
    let first = create(0, 100);
    assert_eq!(start(), first);
}

/// Windows can always list the files, but then with one name each.
#[test]
fn a_file_table_that_cannot_be_read_is_not_needed() {
    for problem in ["no access", "damaged", "moved"] {
        let fake = Fake::new();
        let folder = fake.disk().create(ROOT, "folder", DIR, 0);
        for number in 0..30 {
            let file = fake.disk().create(folder, &format!("{number}"), 0, 0);
            fake.disk().link(file, ROOT, &format!("also {number}"));
        }
        fake.disk().write_table(|_| true);
        match problem {
            "damaged" => fake.disk().table[60 * RECORD_BYTES + 510] ^= 1,
            "moved" => {
                fake.disk().on_read = Some(Box::new(|disk| disk.table_parts[1].start += 1_024));
            }
            _ => fake.disk().can_read_table = false,
        }
        let arena = scan(&FakeDisks(vec![('C', fake.clone())])).unwrap();
        let mut expected = fake.disk().paths();
        expected.retain(|path| !path.contains("also"));
        assert_eq!(expected.len(), 31);
        assert_eq!(paths(&arena), expected);
        assert_eq!(arena.cursors.len(), 1);
    }
}

#[test]
fn damaged_records_of_the_file_table_are_harmless() {
    let mut random = random(1);
    let names = ["short", "a longer name"].map(|name| (ROOT, name.to_owned()));
    let mut fake = Fake::new();
    let mut read = 0;
    for round in 0..40_000 {
        let has_second = round % 2 == 0;
        let mut record = table_record(50, 0, 0, &names, has_second);
        for _ in 0..round % 4 {
            record[random(400)] = random(256) as u8;
        }
        let mut spread_out = SpreadOut::default();
        let mut found = 0;
        if restore(&mut record) == State::Whole
            && let Some(()) = spread_out.take(50, &record, &mut |_| found += 1)
        {
            let result = spread_out.finish(&mut fake, &HashSet::new(), |_| found += 1);
            assert!(result.is_ok() && found <= 4);
            read += 1;
        }
        assert!(round % 4 > 0 || found == 2);
    }
    assert!((15_000..39_000).contains(&read), "{read}");
}

#[test]
fn a_volume_that_cannot_be_read_leaves_the_others_alone() {
    let (good, bad) = (Fake::new(), Fake::new());
    for number in 0..30 {
        for fake in [&good, &bad] {
            let folder = fake.disk().create(ROOT, &format!("dir {number}"), DIR, 0);
            fake.disk().create(folder, "file", 0, 0);
        }
    }
    good.disk().write_table(|_| true);
    bad.disk().write_table(|_| true);
    // It breaks in the middle, after its first files were indexed.
    bad.disk().on_read = Some(Box::new(|disk| disk.is_broken = true));
    let disks = [('C', bad.clone()), ('D', good.clone()), ('E', bad.clone())];
    let arena = scan(&FakeDisks(disks.into())).unwrap();
    assert_eq!(arena.roots, [r"D:\"]);
    assert_eq!(arena.drives, "CDE");
    let letters: Vec<u8> = arena.cursors.iter().map(|c| c.drive_letter).collect();
    assert_eq!(letters, [b'D']);
    assert_eq!(paths(&arena).len(), 60);
    assert!(scan(&FakeDisks(vec![('C', bad)])).is_err());
    assert!(scan(&FakeDisks(vec![])).is_err());

    let both = scan(&FakeDisks(vec![('C', good.clone()), ('D', good)])).unwrap();
    assert_eq!(paths(&both).len(), 120);
}

#[test]
fn rejects_malformed_usn_and_notify_records() {
    use crate::indexer::walker::parse_notify_buffer;
    let count = |bytes: &[u8]| {
        let mut count = 0;
        visit_records(bytes, |_| count += 1)
            .is_ok()
            .then_some(count)
    };
    let record = record(10, 5, 1, REASONS, 0, "a");
    assert_eq!(count(&[&record[..], &record].concat()), Some(2));
    for n in 1..record.len() {
        assert_eq!(count(&record[..n]), None);
    }
    for (field, bad) in [
        (0, 59u16),
        (0, 65),
        (4, 3),
        (56, 3),
        (56, 6),
        (58, 58),
        (58, 61),
    ] {
        let mut corrupt = record.clone();
        corrupt[field..field + 2].copy_from_slice(&bad.to_le_bytes());
        assert_eq!(count(&[&record[..], &corrupt].concat()), None);
    }

    let notify = [0u8, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, b'x', 0, 0, 0];
    for n in 0..14 {
        assert!(parse_notify_buffer(&notify[..n]).is_empty());
    }
    for (field, bad) in [(0, 4), (0, 12), (0, 15), (0, 16), (0, 32), (8, 3), (8, 6)] {
        let mut corrupt = notify;
        corrupt[field] = bad;
        assert!(parse_notify_buffer(&corrupt).is_empty());
    }
}

#[test]
fn ntfs_indexes_appdata_hidden_and_cloud_dirs_while_skipping_protected_and_caches() {
    let hidden = FILE_ATTRIBUTE_HIDDEN.0;
    let system = FILE_ATTRIBUTE_SYSTEM.0;
    let protected = hidden | system;
    let reparse = FILE_ATTRIBUTE_REPARSE_POINT.0;

    let fake = Fake::new();
    let users = fake.disk().create(ROOT, "Users", DIR, 0);
    let user = fake.disk().create(users, "crist", DIR, 0);
    let appdata = fake.disk().create(user, "AppData", DIR | hidden, 0);
    let local = fake.disk().create(appdata, "Local", DIR | system, 0);
    let programs = fake.disk().create(local, "Programs", DIR, 0);
    let rbu = fake.disk().create(programs, "RBU", DIR, 0);
    fake.disk().create(rbu, "rbu.exe", 0, 0);

    let program_data = fake.disk().create(ROOT, "ProgramData", DIR | hidden, 0);
    let pd_ms = fake
        .disk()
        .create(program_data, "Microsoft", DIR | system, 0);
    fake.disk().create(pd_ms, "config.json", 0, 0);

    let ssh = fake.disk().create(user, ".ssh", DIR | hidden, 0);
    fake.disk().create(ssh, "config", hidden, 0);
    fake.disk().create(user, ".env", hidden, 0);

    let onedrive = fake.disk().create(user, "OneDrive", DIR | reparse, 0);
    fake.disk().create(onedrive, "notes.md", 0, 0);

    // Protected OS files/junctions, NTFS metafiles, and high-churn caches stay skipped.
    fake.disk().create(ROOT, "pagefile.sys", protected, 0);
    fake.disk().create(user, "desktop.ini", protected, 0);
    let legacy_junction =
        fake.disk()
            .create(user, "Application Data", DIR | protected | reparse, 0);
    fake.disk().create(legacy_junction, "ignored.txt", 0, 0);
    let recycle = fake.disk().create(ROOT, "$Recycle.Bin", DIR | protected, 0);
    fake.disk().create(recycle, "trashed.txt", 0, 0);
    let svi = fake
        .disk()
        .create(ROOT, "System Volume Information", DIR, 0);
    fake.disk().create(svi, "tracking.log", 0, 0);
    let windows = fake.disk().create(ROOT, "Windows", DIR, 0);
    let winsxs = fake.disk().create(windows, "WinSxS", DIR, 0);
    fake.disk().create(winsxs, "side.dll", 0, 0);
    let gpu_cache = fake.disk().create(local, "GPUCache", DIR, 0);
    fake.disk().create(gpu_cache, "data_0", 0, 0);
    let cache_data = fake.disk().create(local, "Cache_Data", DIR, 0);
    fake.disk().create(cache_data, "f_000001", 0, 0);
    let node_modules = fake.disk().create(user, "node_modules", DIR, 0);
    fake.disk().create(node_modules, "index.js", 0, 0);
    let git = fake.disk().create(user, ".git", DIR | hidden, 0);
    fake.disk().create(git, "HEAD", 0, 0);

    fake.disk().write_table(|_| true);
    let disks = FakeDisks(vec![('C', fake.clone())]);
    let mut arena = scan(&disks).unwrap();
    let indexed = paths(&arena);
    for wanted in [
        r"C:\Users\crist\AppData",
        r"C:\Users\crist\AppData\Local",
        r"C:\Users\crist\AppData\Local\Programs\RBU\rbu.exe",
        r"C:\ProgramData\Microsoft\config.json",
        r"C:\Users\crist\.ssh\config",
        r"C:\Users\crist\.env",
        r"C:\Users\crist\OneDrive\notes.md",
        r"C:\Windows",
    ] {
        assert!(indexed.contains(wanted), "expected {wanted} to be indexed");
    }
    for skipped in [
        r"C:\pagefile.sys",
        r"C:\Users\crist\desktop.ini",
        r"C:\Users\crist\Application Data",
        r"C:\Users\crist\Application Data\ignored.txt",
        r"C:\$Recycle.Bin\trashed.txt",
        r"C:\System Volume Information\tracking.log",
        r"C:\Windows\WinSxS\side.dll",
        r"C:\Users\crist\AppData\Local\GPUCache\data_0",
        r"C:\Users\crist\AppData\Local\Cache_Data\f_000001",
        r"C:\Users\crist\node_modules\index.js",
        r"C:\Users\crist\.git\HEAD",
    ] {
        assert!(
            !indexed.contains(skipped),
            "expected {skipped} to be excluded"
        );
    }
    assert_eq!(indexed, fake.disk().paths());

    // The FSCTL_ENUM_USN_DATA fallback path applies the same filter.
    fake.disk().can_read_table = false;
    let fallback_arena = scan(&disks).unwrap();
    assert_eq!(paths(&fallback_arena), indexed);
    fake.disk().can_read_table = true;

    // Live USN updates keep AppData and OneDrive cloud subfolders in sync too.
    fake.disk().create(rbu, "rbu-gui.exe", 0, 0);
    let cloud_sub = fake.disk().create(onedrive, "Docs", DIR | reparse, 0);
    fake.disk().create(cloud_sub, "spec.pdf", 0, 0);
    let mut follower = Follower::default();
    assert!(follower.catch_up(&mut arena, &disks, later()).unwrap());
    let updated = paths(&arena);
    assert!(updated.contains(r"C:\Users\crist\AppData\Local\Programs\RBU\rbu-gui.exe"));
    assert!(updated.contains(r"C:\Users\crist\OneDrive\Docs\spec.pdf"));
    assert_eq!(updated, fake.disk().paths());
}
