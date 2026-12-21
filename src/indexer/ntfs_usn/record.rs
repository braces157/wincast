use anyhow::{Context, Result, anyhow};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnRecord {
    pub frn: u64,
    pub parent_frn: u64,
    pub usn: i64,
    pub reason: u32,
    pub attributes: u32,
    pub name: String,
}

impl UsnRecord {
    pub fn is_dir(&self) -> bool {
        (self.attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0
    }
}

pub fn for_each_usn_record_v2(buf: &[u8], f: impl FnMut(u64, u64, i64, u32, u32, &[u8])) {
    let _ = visit_usn_records(buf, f);
}

pub(super) fn visit_usn_records(
    mut buf: &[u8],
    mut f: impl FnMut(u64, u64, i64, u32, u32, &[u8]),
) -> Result<()> {
    const HEADER: usize = 60;
    while !buf.is_empty() {
        let header = buf.get(..HEADER).context("truncated USN v2 header")?;
        let len = u32::from_le_bytes(header[..4].try_into()?) as usize;
        let major = u16::from_le_bytes(header[4..6].try_into()?);
        if major != 2 || len < HEADER || len > buf.len() || !len.is_multiple_of(8) {
            return Err(anyhow!("invalid USN v2 record"));
        }
        let (record, rest) = buf.split_at(len);
        let name_len = u16::from_le_bytes(header[56..58].try_into()?) as usize;
        let offset = u16::from_le_bytes(header[58..60].try_into()?) as usize;
        if offset < HEADER
            || !offset.is_multiple_of(2)
            || !name_len.is_multiple_of(2)
            || name_len == 0
        {
            return Err(anyhow!("invalid USN filename range"));
        }
        let name = record
            .get(offset..offset + name_len)
            .context("truncated USN filename")?;
        f(
            u64::from_le_bytes(header[8..16].try_into()?),
            u64::from_le_bytes(header[16..24].try_into()?),
            i64::from_le_bytes(header[24..32].try_into()?),
            u32::from_le_bytes(header[40..44].try_into()?),
            u32::from_le_bytes(header[52..56].try_into()?),
            name,
        );
        buf = rest;
    }
    Ok(())
}

pub(super) fn decode_utf16le_into(raw_bytes: &[u8], out: &mut String) {
    out.clear();
    let units = raw_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c));
    for decoded in char::decode_utf16(units) {
        out.push(decoded.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
}

pub(super) fn decode_utf16le(raw_bytes: &[u8]) -> String {
    let mut out = String::with_capacity(raw_bytes.len() / 2);
    decode_utf16le_into(raw_bytes, &mut out);
    out
}

pub fn parse_usn_records_v2(buf: &[u8]) -> Vec<UsnRecord> {
    let mut out = Vec::new();
    if visit_usn_records(buf, |frn, parent_frn, usn, reason, attributes, raw_name| {
        out.push(UsnRecord {
            frn,
            parent_frn,
            usn,
            reason,
            attributes,
            name: decode_utf16le(raw_name),
        });
    })
    .is_err()
    {
        return Vec::new();
    }
    out
}
