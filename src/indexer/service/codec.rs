use crate::indexer::arena::FileHit;

pub(super) const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

pub(super) const MAX_RESULTS: u32 = 2048;
pub(super) const CMD_STATUS: u8 = 1;
pub(super) const CMD_SEARCH: u8 = 2;
pub(super) const CMD_REBUILD: u8 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceStatusInfo {
    pub ready: bool,
    pub indexed_count: u64,
    pub volumes: Vec<char>,
}

pub fn encode_status_response(ready: bool, count: u64, volumes: &[char]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + volumes.len());
    out.push(1);
    out.push(u8::from(ready));
    out.extend_from_slice(&count.to_le_bytes());
    out.push(volumes.len().min(255) as u8);
    for &c in volumes.iter().take(255) {
        out.push(c as u8);
    }
    out
}

pub fn decode_status_response(buf: &[u8]) -> Option<ServiceStatusInfo> {
    if buf.len() < 11 || buf[0] != 1 {
        return None;
    }
    let ready = buf[1] != 0;
    let indexed_count = u64::from_le_bytes(buf[2..10].try_into().ok()?);
    let vol_len = buf[10] as usize;
    if buf.len() != 11 + vol_len {
        return None;
    }
    let vols = buf
        .get(11..11 + vol_len)?
        .iter()
        .map(|&b| b as char)
        .collect();
    Some(ServiceStatusInfo {
        ready,
        indexed_count,
        volumes: vols,
    })
}

pub fn encode_search_request(query: &str, limit: u32) -> Vec<u8> {
    if query.len() > MAX_FRAME_BYTES - 9 {
        return Vec::new();
    }
    let q = query.as_bytes();
    let mut out = Vec::with_capacity(9 + q.len());
    out.push(CMD_SEARCH);
    out.extend_from_slice(&limit.to_le_bytes());
    out.extend_from_slice(&(q.len() as u32).to_le_bytes());
    out.extend_from_slice(q);
    out
}

pub fn decode_search_request(buf: &[u8]) -> Option<(String, u32)> {
    if buf.len() < 9 || buf[0] != CMD_SEARCH {
        return None;
    }
    let limit = u32::from_le_bytes(buf[1..5].try_into().ok()?);
    let q_len = u32::from_le_bytes(buf[5..9].try_into().ok()?) as usize;
    if buf.len() > MAX_FRAME_BYTES || q_len != buf.len() - 9 {
        return None;
    }
    let query = std::str::from_utf8(&buf[9..]).ok()?.to_string();
    Some((query, limit.clamp(1, MAX_RESULTS)))
}

pub fn encode_search_response(hits: &[FileHit]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + hits.len().min(MAX_RESULTS as usize) * 64);
    out.push(1);
    let mut encoded = 0u32;
    out.extend_from_slice(&encoded.to_le_bytes());
    for h in hits {
        let nb = h.name.as_bytes();
        let pb = h.path.as_bytes();
        if nb.len() > u16::MAX as usize || pb.len() > u16::MAX as usize {
            continue;
        }
        if encoded == MAX_RESULTS || out.len() + 13 + nb.len() + pb.len() > MAX_FRAME_BYTES {
            break;
        }
        encoded += 1;
        out.push(u8::from(h.is_dir));
        out.extend_from_slice(&h.score.to_le_bytes());
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(nb);
        out.extend_from_slice(&(pb.len() as u16).to_le_bytes());
        out.extend_from_slice(pb);
    }
    out[1..5].copy_from_slice(&encoded.to_le_bytes());
    out
}

pub fn decode_search_response(buf: &[u8]) -> Option<Vec<FileHit>> {
    if buf.len() < 5 || buf.len() > MAX_FRAME_BYTES || buf[0] != 1 {
        return None;
    }
    let count = u32::from_le_bytes(buf[1..5].try_into().ok()?) as usize;
    let mut off = 5usize;
    if count > MAX_RESULTS as usize || count > (buf.len() - 5) / 13 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if off + 11 > buf.len() {
            return None;
        }
        let is_dir = buf[off] != 0;
        let score = i64::from_le_bytes(buf[off + 1..off + 9].try_into().ok()?);
        let n_len = u16::from_le_bytes([buf[off + 9], buf[off + 10]]) as usize;
        off += 11;
        let name = std::str::from_utf8(buf.get(off..off + n_len)?)
            .ok()?
            .to_string();
        off += n_len;
        let p_len = u16::from_le_bytes([*buf.get(off)?, *buf.get(off + 1)?]) as usize;
        off += 2;
        let path = std::str::from_utf8(buf.get(off..off + p_len)?)
            .ok()?
            .to_string();
        off += p_len;
        out.push(FileHit {
            name,
            path,
            is_dir,
            score,
        });
    }
    (off == buf.len()).then_some(out)
}
