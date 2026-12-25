use anyhow::{Context, Result, ensure};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

/// What Windows writes about a file, both in the list of all files and in the journal.
#[derive(Debug, Clone, Copy)]
pub(super) struct Record<'b> {
    pub(super) frn: u64,
    pub(super) parent_frn: u64,
    pub(super) reason: u32,
    pub(super) attributes: u32,
    pub(super) raw_name: &'b [u8],
}

const HEADER: usize = 60;

impl Record<'_> {
    pub(super) fn is_dir(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    }

    pub(super) fn name_into(&self, name: &mut String) {
        decode_utf16le_into(self.raw_name, name);
    }

    /// Writes the record down the way Windows does.
    pub(super) fn write_to(&self, out: &mut Vec<u8>) {
        let start = out.len();
        let len = (HEADER + self.raw_name.len()).next_multiple_of(8);
        out.resize(start + len, 0);
        let mut put = |at: usize, bytes: &[u8]| {
            out[start + at..start + at + bytes.len()].copy_from_slice(bytes);
        };
        put(0, &(len as u32).to_le_bytes());
        put(4, &2u16.to_le_bytes());
        put(8, &self.frn.to_le_bytes());
        put(16, &self.parent_frn.to_le_bytes());
        put(40, &self.reason.to_le_bytes());
        put(52, &self.attributes.to_le_bytes());
        put(56, &(self.raw_name.len() as u16).to_le_bytes());
        put(58, &(HEADER as u16).to_le_bytes());
        put(HEADER, self.raw_name);
    }
}

/// Takes apart what Windows returned: where to go on, and the records.
pub(super) fn split_answer(answer: &[u8]) -> Result<(u64, &[u8])> {
    let (next, records) = answer
        .split_first_chunk()
        .context("the answer is too short")?;
    Ok((u64::from_le_bytes(*next), records))
}

/// When the first change in the journal's answer happened, in steps of 100 ns since 1601.
pub(super) fn time_of_first(records: &[u8]) -> Option<u64> {
    u64_at(records, 32)
}

pub(super) fn bytes_at<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

pub(super) fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes_at(bytes, at).map(u16::from_le_bytes)
}

pub(super) fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes_at(bytes, at).map(u32::from_le_bytes)
}

pub(super) fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    bytes_at(bytes, at).map(u64::from_le_bytes)
}

pub(super) fn visit_records(mut buf: &[u8], mut visit: impl FnMut(Record)) -> Result<()> {
    while !buf.is_empty() {
        let header = buf.get(..HEADER).context("truncated USN v2 header")?;
        let len = u32::from_le_bytes(header[..4].try_into()?) as usize;
        let major = u16::from_le_bytes(header[4..6].try_into()?);
        ensure!(
            major == 2 && (HEADER..=buf.len()).contains(&len) && len.is_multiple_of(8),
            "invalid USN v2 record"
        );
        let (record, rest) = buf.split_at(len);
        let name_len = u16::from_le_bytes(header[56..58].try_into()?) as usize;
        let offset = u16::from_le_bytes(header[58..60].try_into()?) as usize;
        ensure!(
            offset >= HEADER
                && offset.is_multiple_of(2)
                && name_len > 0
                && name_len.is_multiple_of(2),
            "invalid USN filename range"
        );
        visit(Record {
            frn: u64::from_le_bytes(header[8..16].try_into()?),
            parent_frn: u64::from_le_bytes(header[16..24].try_into()?),
            reason: u32::from_le_bytes(header[40..44].try_into()?),
            attributes: u32::from_le_bytes(header[52..56].try_into()?),
            raw_name: record
                .get(offset..offset + name_len)
                .context("truncated USN filename")?,
        });
        buf = rest;
    }
    Ok(())
}

pub(super) fn decode_utf16le_into(raw: &[u8], out: &mut String) {
    out.clear();
    let units = raw.as_chunks::<2>().0;
    // Nearly all names are plain ASCII.
    let mut ascii = [0; 256];
    let mut all_bits = 0;
    for (byte, unit) in ascii.iter_mut().zip(units) {
        *byte = unit[0];
        all_bits |= u16::from_le_bytes(*unit);
    }
    if all_bits < 0x80
        && let Some(Ok(name)) = ascii.get(..units.len()).map(std::str::from_utf8)
    {
        out.push_str(name);
        return;
    }
    let units = units.iter().map(|unit| u16::from_le_bytes(*unit));
    out.extend(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
}
