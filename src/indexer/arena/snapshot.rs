use super::{
    FLAG_ALIVE, FLAG_IS_DIR, FLAG_NON_ASCII, FileArena, FileNode, FrnStore, MAX_NAME_LEN,
    NO_PARENT, VolumeCursor,
};
use crate::indexer::query::hash_ext_raw;
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, Write};
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
#[cfg(windows)]
use windows::core::PCWSTR;

pub(super) const SNAPSHOT_MAGIC: &[u8; 4] = b"TCFX";
pub(super) const SNAPSHOT_VERSION: u32 = 1;
static SNAPSHOT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl FileArena {
    pub fn save_snapshot(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let (tmp, file) = {
            let mut attempts = 0usize;
            loop {
                let candidate = snapshot_temp_path(path);
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(file) => break (candidate, file),
                    Err(err)
                        if err.kind() == std::io::ErrorKind::AlreadyExists && attempts < 16 =>
                    {
                        attempts += 1;
                    }
                    Err(err) => {
                        return Err(anyhow::Error::new(err)
                            .context(format!("create {}", candidate.display())));
                    }
                }
            }
        };
        let write_result = (|| -> Result<()> {
            let mut w = BufWriter::new(file);
            let compacted = (self.nodes.len() > self.alive_count).then(|| self.compacted_storage());
            let (nodes, names): (&[FileNode], &[u8]) = match &compacted {
                Some((nodes, names, _)) => (nodes.as_slice(), names.as_slice()),
                None => (self.nodes.as_slice(), self.names.as_slice()),
            };
            w.write_all(SNAPSHOT_MAGIC)?;
            w.write_all(&SNAPSHOT_VERSION.to_le_bytes())?;
            w.write_all(&(self.roots.len() as u32).to_le_bytes())?;
            for r in &self.roots {
                let b = r.as_bytes();
                w.write_all(&(b.len() as u32).to_le_bytes())?;
                w.write_all(b)?;
            }
            w.write_all(&(self.cursors.len() as u32).to_le_bytes())?;
            for c in &self.cursors {
                w.write_all(&[c.volume_id, c.drive_letter])?;
                w.write_all(&c.journal_id.to_le_bytes())?;
                w.write_all(&c.next_usn.to_le_bytes())?;
            }
            w.write_all(&(nodes.len() as u32).to_le_bytes())?;
            w.write_all(&(names.len() as u64).to_le_bytes())?;
            for n in nodes {
                w.write_all(&n.parent.to_le_bytes())?;
                w.write_all(&n.name_off.to_le_bytes())?;
                w.write_all(&n.name_len().to_le_bytes())?;
                w.write_all(&n.ext_hash().to_le_bytes())?;
                let snap_flags = (if n.is_dir() { FLAG_IS_DIR } else { 0 })
                    | (if n.is_alive() { FLAG_ALIVE } else { 0 });
                w.write_all(&[snap_flags, n.depth(), 0u8])?;
            }
            w.write_all(names)?;
            w.flush()?;
            w.get_ref().sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = replace_file_atomic(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    pub fn load_snapshot(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let file_len = file.metadata()?.len();
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        if &magic != SNAPSHOT_MAGIC {
            bail!("invalid snapshot magic");
        }
        let version = read_u32(&mut r)?;
        if version != SNAPSHOT_VERSION {
            bail!("unsupported snapshot version {version}");
        }
        let root_count = read_u32(&mut r)? as usize;
        if root_count > 1024 {
            bail!("excessive root count {root_count}");
        }
        let mut roots = Vec::with_capacity(root_count);
        for _ in 0..root_count {
            let len = read_u32(&mut r)? as usize;
            if len > 4096 {
                bail!("excessive root path len");
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf)?;
            roots.push(String::from_utf8(buf)?);
        }

        let cursor_count = read_u32(&mut r)? as usize;
        if cursor_count > 64 {
            bail!("excessive cursor count");
        }
        let mut cursors = Vec::with_capacity(cursor_count);
        for _ in 0..cursor_count {
            let mut hdr = [0u8; 2];
            r.read_exact(&mut hdr)?;
            let journal_id = read_u64(&mut r)?;
            let next_usn = read_i64(&mut r)?;
            cursors.push(VolumeCursor {
                volume_id: hdr[0],
                drive_letter: hdr[1],
                journal_id,
                next_usn,
            });
        }

        let node_count = read_u32(&mut r)? as usize;
        let names_len_u64 = read_u64(&mut r)?;
        let Ok(names_len) = usize::try_from(names_len_u64) else {
            bail!("snapshot names length exceeds addressable memory");
        };
        if node_count > 20_000_000 || names_len > 1_024 * 1_024 * 1_024 {
            bail!("snapshot exceeds safety bounds");
        }
        let Some(nodes_bytes) = (node_count as u64).checked_mul(15) else {
            bail!("snapshot node table size overflow");
        };
        let Some(declared_bytes) = nodes_bytes.checked_add(names_len_u64) else {
            bail!("snapshot payload size overflow");
        };
        let header_pos = r.stream_position()?;
        let remaining = file_len.saturating_sub(header_pos);
        if declared_bytes > remaining {
            bail!(
                "snapshot payload is truncated: declares {declared_bytes} bytes, only {remaining} remain"
            );
        }

        let mut raw_nodes: Vec<(u32, u32, u16, u8, u8)> = Vec::with_capacity(node_count);
        let mut alive_count = 0usize;
        for node_idx in 0..node_count {
            let mut rec = [0u8; 15];
            r.read_exact(&mut rec)?;
            let parent = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
            let name_off = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
            let name_len = u16::from_le_bytes([rec[8], rec[9]]);
            let flags = rec[12] & (FLAG_IS_DIR | FLAG_ALIVE);
            let depth = rec[13];
            if parent != NO_PARENT && (parent as usize >= node_count || parent == node_idx as u32) {
                bail!("corrupt parent index {parent} for node {node_idx}");
            }
            if (flags & FLAG_ALIVE) != 0 {
                alive_count += 1;
            }
            raw_nodes.push((parent, name_off, name_len, flags, depth));
        }

        let mut names = vec![0u8; names_len];
        r.read_exact(&mut names)?;

        let mut nodes = Vec::with_capacity(raw_nodes.len());
        for (parent, name_off, raw_name_len, mut flags, raw_depth) in raw_nodes {
            // Bulk NTFS loads can intern many nodes into the same byte range.
            let start = name_off as usize;
            let end = start.saturating_add(raw_name_len as usize);
            if end > names.len() {
                bail!("corrupt node name slice");
            }
            let raw_slice = &names[start..end];
            let capped_len = cap_utf8_bytes(raw_slice, MAX_NAME_LEN);
            let slice = std::str::from_utf8(raw_slice)?;
            let capped = &slice[..capped_len];
            let non_ascii = !slice.is_ascii();
            let ext_hash = if (flags & FLAG_IS_DIR) != 0 {
                0
            } else {
                hash_ext_raw(capped)
            };
            if non_ascii {
                flags |= FLAG_NON_ASCII;
            }
            nodes.push(FileNode::new(
                parent,
                name_off,
                capped_len as u16,
                ext_hash,
                flags,
                raw_depth,
            ));
        }
        validate_parent_graph(&nodes)?;

        let mut arena = Self {
            nodes,
            names,
            alive_count,
            frn_store: FrnStore::default(),
            path_index: HashMap::new(),
            names_intern: None,
            cursors,
            roots,
        };
        arena.rebuild_path_index();
        Ok(arena)
    }
}
fn validate_parent_graph(nodes: &[FileNode]) -> Result<()> {
    // Parent bounds were checked while reading each record. Mark each chain
    // twice at most, including forward links from directories moved after scan.
    #[derive(Clone, Copy, PartialEq)]
    enum Visit {
        New,
        Visiting,
        Done,
    }
    let mut state = vec![Visit::New; nodes.len()];
    for start in 0..nodes.len() {
        let mut idx = start as u32;
        while idx != NO_PARENT {
            match state[idx as usize] {
                Visit::Done => break,
                Visit::Visiting => bail!("cycle in snapshot parent graph at {idx}"),
                Visit::New => state[idx as usize] = Visit::Visiting,
            }
            idx = nodes[idx as usize].parent;
        }
        idx = start as u32;
        while idx != NO_PARENT && state[idx as usize] == Visit::Visiting {
            state[idx as usize] = Visit::Done;
            idx = nodes[idx as usize].parent;
        }
    }
    Ok(())
}

pub(super) fn snapshot_temp_path(path: &Path) -> PathBuf {
    let sequence = SNAPSHOT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "snapshot.bin".into());
    path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        sequence
    ))
}

#[cfg(windows)]
fn replace_file_atomic(src: &Path, dst: &Path) -> Result<()> {
    let src_wide: Vec<u16> = src
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_wide: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Both paths are valid NUL-terminated UTF-16 buffers for the duration of the call.
    unsafe {
        MoveFileExW(
            PCWSTR(src_wide.as_ptr()),
            PCWSTR(dst_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .with_context(|| format!("replace snapshot {}", dst.display()))
}

#[cfg(not(windows))]
fn replace_file_atomic(src: &Path, dst: &Path) -> Result<()> {
    std::fs::rename(src, dst).with_context(|| format!("replace snapshot {}", dst.display()))
}

fn cap_utf8_bytes(bytes: &[u8], max_bytes: usize) -> usize {
    if bytes.len() <= max_bytes {
        return bytes.len();
    }
    let mut end = max_bytes;
    while end > 0 && (bytes[end] & 0xC0) == 0x80 {
        end -= 1;
    }
    end
}

fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_i64(r: &mut impl Read) -> Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(i64::from_le_bytes(b))
}
