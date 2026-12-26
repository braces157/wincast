//! The index as a file that can be used in place.
//!
//! Each list starts on a page of its own. The ones that grow are followed by some empty room.

use super::column::{Column, MappedFile, PAGE_BYTES, Plain, as_bytes};
use super::frn::VolumeFrnTable;
use super::mutation::MAX_LOOSE_IN_FILE;
use super::names::{Names, hash, mix, place_hash};
use super::{FileArena, NO_PARENT, VolumeCursor};
use anyhow::{Context, Result, bail, ensure};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: [u8; 4] = *b"TCFX";
/// Counts up when the format changes, and also when older files have something missing in them.
const VERSION: u32 = 3;
/// Magic, version, checksum and the number of parts. Then the parts themselves.
const HEADER_BYTES: usize = 24;
const PART_BYTES: usize = 32;
const MAX_PARTS: usize = (PAGE_BYTES - HEADER_BYTES) / PART_BYTES;
const ROOM_FOR_NAME_BYTES: usize = 32 * MAX_LOOSE_IN_FILE;
static TEMP_FILES: AtomicU64 = AtomicU64::new(0);

/// A list in the file.
#[derive(Clone, Copy)]
struct Part {
    at: usize,
    len: usize,
    room: usize,
    item_bytes: usize,
}

impl Part {
    fn numbers(&self) -> [u64; 4] {
        [self.at, self.len, self.room, self.item_bytes].map(|number| number as u64)
    }

    /// Continues a checksum with this list and where it is.
    fn checksum(&self, before: u64, bytes: &[u8]) -> u64 {
        self.numbers()
            .into_iter()
            .fold(mix(before, hash(bytes)), mix)
    }
}

struct Writer {
    file: BufWriter<File>,
    at: usize,
    parts: Vec<Part>,
    checksum: u64,
}

impl Writer {
    fn list<T: Plain>(&mut self, list: &[T], spare: usize) -> Result<()> {
        let part = Part {
            at: self.at,
            len: list.len(),
            room: list.len() + spare,
            item_bytes: size_of::<T>(),
        };
        let bytes = as_bytes(list);
        self.file.write_all(bytes)?;
        self.checksum = part.checksum(self.checksum, bytes);
        self.at = (part.at + part.room * part.item_bytes).next_multiple_of(PAGE_BYTES);
        let empty = (self.at - part.at - bytes.len()) as u64;
        std::io::copy(&mut std::io::repeat(0).take(empty), &mut self.file)?;
        self.parts.push(part);
        Ok(())
    }

    /// The header comes last, so a file that was cut short is never taken for a whole one.
    fn finish(mut self) -> Result<()> {
        ensure!(self.parts.len() <= MAX_PARTS, "too many volumes");
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&MAGIC)?;
        self.file.write_all(&VERSION.to_le_bytes())?;
        self.file.write_all(&self.checksum.to_le_bytes())?;
        self.file
            .write_all(&(self.parts.len() as u64).to_le_bytes())?;
        for part in &self.parts {
            for number in part.numbers() {
                self.file.write_all(&number.to_le_bytes())?;
            }
        }
        self.file.flush()?;
        Ok(())
    }
}

struct Reader {
    file: Arc<MappedFile>,
    parts: std::vec::IntoIter<Part>,
    /// Leave the lists in the file instead of copying them.
    in_place: bool,
}

impl Reader {
    fn open(path: &Path, in_place: bool) -> Result<Self> {
        let file = MappedFile::open(path)?;
        let bytes = file.bytes();
        let page = bytes.get(..PAGE_BYTES).context("the file is too short")?;
        let number = |at: usize| u64::from_le_bytes(page[at..at + 8].try_into().unwrap_or([0; 8]));
        ensure!(page[..4] == MAGIC, "not an index");
        ensure!(page[4..8] == VERSION.to_le_bytes(), "another version");
        let count = number(16) as usize;
        ensure!(count <= MAX_PARTS, "too many parts");
        let mut parts = Vec::with_capacity(count);
        let mut checksum = 0;
        for at in (HEADER_BYTES..).step_by(PART_BYTES).take(count) {
            let part = Part {
                at: usize::try_from(number(at))?,
                len: usize::try_from(number(at + 8))?,
                room: usize::try_from(number(at + 16))?,
                item_bytes: usize::try_from(number(at + 24))?,
            };
            let end = part.len.checked_mul(part.item_bytes);
            let end = end.and_then(|bytes| bytes.checked_add(part.at));
            let list = end.and_then(|end| bytes.get(part.at..end));
            checksum = part.checksum(checksum, list.context("the file is cut short")?);
            parts.push(part);
        }
        ensure!(checksum == number(8), "the file is damaged");
        Ok(Self {
            file: Arc::new(file),
            parts: parts.into_iter(),
            in_place,
        })
    }

    fn list<T: Plain>(&mut self) -> Result<Column<T>> {
        let part = self.parts.next().context("a part is missing")?;
        ensure!(part.item_bytes == size_of::<T>(), "not the expected part");
        let list = Column::from_file(&self.file, part.at, part.len, part.room);
        let list = list.context("a part does not fit in the file")?;
        Ok(match self.in_place {
            true => list,
            false => list.to_vec().into(),
        })
    }
}

/// The small things, as plain numbers and texts.
#[derive(Default)]
struct Details(Vec<u8>);

impl Details {
    fn put(&mut self, number: u64) {
        self.0.extend_from_slice(&number.to_le_bytes());
    }

    fn put_text(&mut self, text: &str) {
        self.put(text.len() as u64);
        self.0.extend_from_slice(text.as_bytes());
    }
}

fn take(details: &mut &[u8]) -> Result<u64> {
    let mut number = [0; 8];
    details.read_exact(&mut number)?;
    Ok(u64::from_le_bytes(number))
}

/// A count of things that take up at least eight bytes each.
fn take_count(details: &mut &[u8]) -> Result<usize> {
    let count = usize::try_from(take(details)?)?;
    ensure!(count <= details.len() / 8, "a count is too high");
    Ok(count)
}

fn take_text(details: &mut &[u8]) -> Result<String> {
    let len = usize::try_from(take(details)?)?;
    let (text, rest) = details
        .split_at_checked(len)
        .context("a text is cut short")?;
    *details = rest;
    Ok(std::str::from_utf8(text)?.to_owned())
}

/// A finished file that has not taken the place of the old one yet.
#[must_use]
pub(crate) struct NewSnapshot {
    temp: PathBuf,
    path: PathBuf,
}

impl NewSnapshot {
    /// Fails while an index is used from the old file.
    pub(crate) fn put_in_place(self) -> Result<()> {
        std::fs::rename(&self.temp, &self.path)
            .with_context(|| format!("replace {}", self.path.display()))
    }
}

impl Drop for NewSnapshot {
    fn drop(&mut self) {
        // Nothing is left there once it is in place.
        let _ = std::fs::remove_file(&self.temp);
    }
}

impl FileArena {
    pub fn save_snapshot(&self, path: &Path) -> Result<()> {
        self.write_beside(path)?.put_in_place()
    }

    /// Reads an index into memory.
    pub fn load_snapshot(path: &Path) -> Result<Self> {
        Self::open(path, false)
    }

    /// Uses an index from its file. Windows loads the parts that are needed, and nothing has to
    /// stay in memory. The file cannot be replaced meanwhile.
    pub fn use_snapshot(path: &Path) -> Result<Self> {
        Self::open(path, true)
    }

    pub(crate) fn is_in_file(&self) -> bool {
        self.nodes.is_in_file()
    }

    /// Writes the index into a new file in the same folder.
    pub(crate) fn write_beside(&self, path: &Path) -> Result<NewSnapshot> {
        ensure!(
            self.loading.is_none() && self.changed_dirs.is_empty(),
            "the index is still changing"
        );
        if let Some(folder) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
            std::fs::create_dir_all(folder)
                .with_context(|| format!("create {}", folder.display()))?;
        }
        let temp = snapshot_temp_path(path);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("create {}", temp.display()))?;
        let new = NewSnapshot {
            temp,
            path: path.to_owned(),
        };
        let mut writer = Writer {
            file: BufWriter::new(file),
            at: PAGE_BYTES,
            parts: Vec::new(),
            checksum: 0,
        };
        writer.file.write_all(&[0; PAGE_BYTES])?;
        writer.list(&self.nodes, MAX_LOOSE_IN_FILE)?;
        writer.list(&self.names.lower, ROOM_FOR_NAME_BYTES)?;
        writer.list(&self.names.starts, MAX_LOOSE_IN_FILE)?;
        writer.list(&self.names.capitals, ROOM_FOR_NAME_BYTES / 64)?;
        writer.list(&self.names.letters, MAX_LOOSE_IN_FILE)?;
        writer.list(&self.groups, 0)?;
        writer.list(&self.details().0, 0)?;
        for volume in &self.frn_store.volumes {
            let (frns, nodes) = volume.sorted(Some);
            writer.list(&frns, 0)?;
            writer.list(&nodes, 0)?;
        }
        writer.finish()?;
        Ok(new)
    }

    fn details(&self) -> Details {
        let mut details = Details::default();
        details.put(self.alive_count as u64);
        details.put(self.scanned_at);
        details.put_text(&self.drives);
        details.put(self.roots.len() as u64);
        for root in &self.roots {
            details.put_text(root);
        }
        details.put(self.cursors.len() as u64);
        for cursor in &self.cursors {
            details.put(cursor.volume_id.into());
            details.put(cursor.drive_letter.into());
            details.put(cursor.journal_id);
            details.put(cursor.next_usn as u64);
        }
        details.put(self.renamed.len() as u64);
        for &idx in &self.renamed {
            details.put(idx.into());
        }
        details.put(self.names.odd.len() as u64);
        for (&id, name) in &self.names.odd {
            details.put(id.into());
            details.put_text(name);
        }
        details
    }

    fn open(path: &Path, in_place: bool) -> Result<Self> {
        let mut file = Reader::open(path, in_place)?;
        let mut arena = Self {
            nodes: file.list()?,
            names: Names {
                lower: file.list()?,
                starts: file.list()?,
                capitals: file.list()?,
                letters: file.list()?,
                ..Names::default()
            },
            groups: file.list()?,
            ..Self::default()
        };
        let details = file.list::<u8>()?;
        arena.read_details(&mut &*details)?;
        while file.parts.len() > 0 {
            arena.frn_store.volumes.push(VolumeFrnTable {
                frns: file.list()?,
                nodes: file.list()?,
                ..VolumeFrnTable::default()
            });
        }
        if !arena.is_consistent() {
            bail!("the index contradicts itself");
        }
        let loose = arena.loose_nodes().filter_map(|idx| {
            let node = arena.nodes[idx as usize];
            let name = arena.names.lower(node.name());
            node.is_alive()
                .then(|| (place_hash(node.parent, name), idx))
        });
        arena.loose = loose.collect();
        Ok(arena)
    }

    fn read_details(&mut self, details: &mut &[u8]) -> Result<()> {
        self.alive_count = usize::try_from(take(details)?)?;
        self.scanned_at = take(details)?;
        self.drives = take_text(details)?;
        for _ in 0..take_count(details)? {
            self.roots.push(take_text(details)?);
        }
        for _ in 0..take_count(details)? {
            self.cursors.push(VolumeCursor {
                volume_id: u8::try_from(take(details)?)?,
                drive_letter: u8::try_from(take(details)?)?,
                journal_id: take(details)?,
                next_usn: take(details)? as i64,
            });
        }
        for _ in 0..take_count(details)? {
            self.renamed.push(u32::try_from(take(details)?)?);
        }
        for _ in 0..take_count(details)? {
            let id = u32::try_from(take(details)?)?;
            self.names.odd.insert(id, take_text(details)?.into());
        }
        Ok(())
    }

    /// Whether every number points at something, so that nothing can go wrong later.
    fn is_consistent(&self) -> bool {
        let (nodes, names) = (self.nodes.len() as u32, self.names.len() as u32);
        let alive = self.nodes.iter().filter(|node| node.is_alive()).count();
        let volumes = &self.frn_store.volumes;
        self.names.is_valid()
            && alive == self.alive_count
            && self.sorted_names() <= names
            && self.groups.is_sorted()
            && self.groups.first().is_none_or(|&first| first == 0)
            && self.grouped_nodes() <= nodes
            && self.renamed.iter().all(|&idx| idx < self.grouped_nodes())
            && self.nodes.iter().all(|node| {
                node.name() < names && (node.parent < nodes || node.parent == NO_PARENT)
            })
            && volumes.iter().all(|volume| {
                volume.frns.len() == volume.nodes.len()
                    && volume.frns.is_sorted()
                    && volume.nodes.iter().all(|&idx| idx < nodes)
            })
    }
}

/// Removes new files that were never finished, because the computer or the program stopped.
/// Only for a path that no other process writes to.
pub(crate) fn remove_unfinished(path: &Path) {
    let start = temp_name_start(path);
    let files = path.parent().and_then(|folder| folder.read_dir().ok());
    for file in files.into_iter().flatten().flatten() {
        let name = file.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&start) && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

pub(super) fn snapshot_temp_path(path: &Path) -> PathBuf {
    let sequence = TEMP_FILES.fetch_add(1, Ordering::Relaxed);
    let (start, process) = (temp_name_start(path), std::process::id());
    path.with_file_name(format!("{start}{process}.{sequence}.tmp"))
}

fn temp_name_start(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    format!(".{}.", name.to_string_lossy())
}
