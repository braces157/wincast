//! Reads the names of all files straight from the disk.
//!
//! When Windows lists the files of a volume, it tells one name for each. But a file can have
//! several, in different folders, and only the file table has them all.

use super::record::{Record, bytes_at, u16_at, u32_at, u64_at, visit_records};
use super::volume::Volume;
use anyhow::{Context, Result, bail, ensure};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

/// How much is read at once. Tests change the disk between two reads.
const CHUNK_BYTES: usize = if cfg!(test) { 16 * 1024 } else { 1024 * 1024 };
pub(super) const PAGE_BYTES: usize = 4_096;
/// The end of each stretch of this length shows whether all of a record was written.
const STRETCH_BYTES: usize = 512;
const MAX_TRIES: u32 = 20;

const IN_USE: u16 = 1;
const IS_DIR: u16 = 2;
/// What a record is made of. The parts are sorted by these numbers.
const STANDARD_INFORMATION: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
/// Marks a second, short name for old programs, such as `PROGRA~1`.
const SHORT_NAME: u8 = 2;

/// Where the file table is on the volume, in bytes.
pub(in crate::indexer) struct TableLayout {
    /// Must fit in a page.
    pub(super) record_bytes: usize,
    pub(super) parts: Vec<Range<u64>>,
}

/// Calls `found` for every name of every file, except those of the files that are returned.
pub(super) fn read_names(
    volume: &mut dyn Volume,
    stop: &AtomicBool,
    mut found: impl FnMut(Record),
) -> Result<SpreadOut> {
    let table = volume.table_layout()?;
    let mut buf = vec![0; CHUNK_BYTES + PAGE_BYTES];
    let buf = page_aligned(&mut buf);
    let mut spread_out = SpreadOut::default();
    let mut number = 0;
    for part in &table.parts {
        for start in part.clone().step_by(CHUNK_BYTES) {
            ensure!(!stop.load(Ordering::Relaxed), "stopped");
            let len = CHUNK_BYTES.min((part.end - start) as usize);
            volume.read_at(start, &mut buf[..len])?;
            let records = buf[..len].chunks_exact_mut(table.record_bytes);
            for (at, record) in (start..).step_by(table.record_bytes).zip(records) {
                let mut state = restore(record);
                if state == State::Unfinished {
                    state = read_again(volume, at, record)?;
                }
                if state == State::Whole {
                    let read = spread_out.take(number, record, &mut found);
                    read.context("a damaged record")?;
                }
                number += 1;
            }
        }
    }
    // The table can grow in the meantime, but what was read must still be in the same place.
    let now = volume.table_layout()?.parts;
    let has_stayed = |(at, part): (usize, &Range<u64>)| {
        now.get(at)
            .is_some_and(|now| now.start == part.start && now.end >= part.end)
    };
    ensure!(
        table.parts.iter().enumerate().all(has_stayed),
        "the file table was moved"
    );
    Ok(spread_out)
}

/// The part that starts at a page, because the disk writes straight into the buffer.
fn page_aligned(buf: &mut [u8]) -> &mut [u8] {
    let start = buf.as_ptr().align_offset(PAGE_BYTES);
    let len = buf.len() - PAGE_BYTES;
    &mut buf[start..start + len]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Unused,
    /// Windows is writing it at this moment.
    Unfinished,
    Whole,
}

/// The last two bytes of each stretch were replaced by a mark when the record was written, and
/// kept at its start. This puts them back.
pub(super) fn restore(record: &mut [u8]) -> State {
    let is_used =
        |record: &[u8]| Some(record.starts_with(b"FILE") && u16_at(record, 22)? & IN_USE != 0);
    if is_used(record) != Some(true) {
        return State::Unused;
    }
    let mut put_back = || {
        let kept_at = usize::from(u16_at(record, 4)?);
        let count = usize::from(u16_at(record, 6)?).checked_sub(1)?;
        let mark: [u8; 2] = bytes_at(record, kept_at)?;
        if count * STRETCH_BYTES != record.len() {
            return None;
        }
        for stretch in 0..count {
            let end = (stretch + 1) * STRETCH_BYTES;
            let kept: [u8; 2] = bytes_at(record, kept_at + 2 * (stretch + 1))?;
            if record[end - 2..end] != mark {
                return None;
            }
            record[end - 2..end].copy_from_slice(&kept);
        }
        Some(())
    };
    match put_back() {
        Some(()) => State::Whole,
        None => State::Unfinished,
    }
}

fn read_again(volume: &mut dyn Volume, at: u64, record: &mut [u8]) -> Result<State> {
    let mut buf = [0; 2 * PAGE_BYTES];
    let page = page_aligned(&mut buf);
    let inside = at as usize % PAGE_BYTES;
    for _ in 0..MAX_TRIES {
        std::thread::sleep(Duration::from_millis(1));
        volume.read_at(at - inside as u64, page)?;
        record.copy_from_slice(&page[inside..inside + record.len()]);
        let state = restore(record);
        if state != State::Unfinished {
            return Ok(state);
        }
    }
    bail!("a damaged record");
}

/// Files that need more than one record, because they have many names or are in many pieces.
#[derive(Default)]
pub(super) struct SpreadOut {
    /// The attributes of these files. Only their first record has them.
    files: HashMap<u64, u32>,
    /// The names from all of their records, in the form that `visit_records` reads.
    names: Vec<u8>,
}

impl SpreadOut {
    /// Finds the names in a record. `None` if it is damaged.
    pub(super) fn take(
        &mut self,
        number: u64,
        record: &[u8],
        found: &mut impl FnMut(Record),
    ) -> Option<()> {
        let owner = u64_at(record, 32)?;
        let frn = match owner {
            0 => number | u64::from(u16_at(record, 16)?) << 48,
            _ => owner,
        };
        let mut attributes = match u16_at(record, 22)? & IS_DIR {
            0 => 0,
            _ => FILE_ATTRIBUTE_DIRECTORY.0,
        };
        let mut is_spread_out = false;
        let mut at = usize::from(u16_at(record, 20)?);
        loop {
            let kind = u32_at(record, at)?;
            if kind > FILE_NAME {
                return Some(());
            }
            let len = u32_at(record, at + 4)? as usize;
            let part = record.get(at..at.checked_add(len)?)?;
            match kind {
                STANDARD_INFORMATION => attributes |= u32_at(value(part)?, 32)?,
                ATTRIBUTE_LIST => {
                    is_spread_out = true;
                    self.files.insert(frn, attributes);
                }
                FILE_NAME => {
                    let value = value(part)?;
                    let end = 66 + 2 * usize::from(*value.get(64)?);
                    let name = Record {
                        frn,
                        parent_frn: u64_at(value, 0)?,
                        reason: 0,
                        attributes,
                        raw_name: value.get(66..end)?,
                    };
                    if *value.get(65)? == SHORT_NAME || name.raw_name.is_empty() {
                        // Nobody looks for these.
                    } else if owner == 0 && !is_spread_out {
                        found(name);
                    } else {
                        name.write_to(&mut self.names);
                    }
                }
                _ => {}
            }
            // Even the smallest part has a head.
            at += len.max(16);
        }
    }

    /// Calls `found` for every name of these files. `changed` are those that something happened
    /// to while their records may not have been on the disk yet.
    pub(super) fn finish(
        mut self,
        volume: &mut dyn Volume,
        changed: &HashSet<u64>,
        mut found: impl FnMut(Record),
    ) -> Result<()> {
        self.files.retain(|&frn, &mut attributes| {
            // Names can move from one record to another, and perhaps only one of them was on the
            // disk already. So Windows is asked for these few.
            let names = changed.contains(&frn).then(|| volume.names_of(frn).ok());
            let names = names.flatten();
            for (folder, name) in names.iter().flatten() {
                found(Record {
                    frn,
                    parent_frn: *folder,
                    reason: 0,
                    attributes,
                    raw_name: name,
                });
            }
            names.is_none()
        });
        visit_records(&self.names, |name| {
            if let Some(&attributes) = self.files.get(&name.frn) {
                found(Record { attributes, ..name });
            }
        })
    }
}

/// The content of a part that is in the record itself, as names always are.
fn value(part: &[u8]) -> Option<&[u8]> {
    let start = usize::from(u16_at(part, 20)?);
    let len = u32_at(part, 16)? as usize;
    let is_here = *part.get(8)? == 0;
    part.get(start..start.checked_add(len)?).filter(|_| is_here)
}
