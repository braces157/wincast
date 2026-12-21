use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use super::{RgbaIcon, write_rgba_png};

const STALE_TMP_MAX_AGE: Duration = Duration::from_secs(300);
const MAX_CACHED_PNG_DIM: u32 = 16_384;
const MAX_CACHED_PNG_RGBA_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn disk_cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    let hash = blake3::hash(key.as_bytes()).to_hex();
    cache_dir.join(format!("v3_{hash}.png"))
}

pub(crate) fn prune_disk_cache(cache_dir: &Path, max_files: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut v3_files: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with("v1_") || name.starts_with("v2_") {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if name.ends_with(".tmp") {
            let stale = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > STALE_TMP_MAX_AGE);
            if stale {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if name.starts_with("v3_") && name.ends_with(".png") {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            v3_files.push((path, modified, meta.len()));
        }
    }

    v3_files.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut total_files = v3_files.len();
    let mut total_bytes: u64 = v3_files.iter().map(|(_, _, len)| *len).sum();
    for (path, _, len) in v3_files {
        if total_files <= max_files && total_bytes <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_files = total_files.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

static PNG_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn save_png_file(path: &Path, icon: &RgbaIcon) -> Option<()> {
    let counter = PNG_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("png.{}.{counter}.tmp", std::process::id()));
    let result = (|| -> Option<()> {
        let file = std::fs::File::create(&tmp).ok()?;
        let mut writer = BufWriter::new(file);
        write_rgba_png(&mut writer, icon.width, icon.height, &icon.rgba)?;
        writer.flush().ok()?;
        std::fs::rename(&tmp, path).ok()?;
        Some(())
    })();
    if result.is_none() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub(super) fn load_png_file(path: &Path) -> Option<RgbaIcon> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::ALPHA | png::Transformations::STRIP_16,
    );
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width == 0 || height == 0 || width > MAX_CACHED_PNG_DIM || height > MAX_CACHED_PNG_DIM {
        return None;
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if expected_len > MAX_CACHED_PNG_RGBA_BYTES {
        return None;
    }
    let output_size = reader.output_buffer_size();
    if output_size == 0 || output_size > expected_len {
        return None;
    }
    let mut buf = vec![0u8; output_size];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    if info.buffer_size() != expected_len || buf.len() < expected_len {
        return None;
    }
    buf.truncate(expected_len);
    Some(RgbaIcon {
        width: info.width,
        height: info.height,
        rgba: buf,
    })
}
