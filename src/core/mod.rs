pub mod engine;
pub mod settings;
pub mod storage;
pub mod types;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const FRECENCY_LAMBDA: f64 = 0.05;
static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn decay_score(launches: i64, last_used_epoch: i64, now_epoch: i64) -> f64 {
    let delta_days = ((now_epoch - last_used_epoch).max(0) as f64) / 86_400.0;
    (launches.max(0) as f64) * (-FRECENCY_LAMBDA * delta_days).exp()
}

pub fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

pub fn expand_quicklink(template: &str, query: &str) -> String {
    template.replace("{query}", &url_encode_component(query))
}

pub fn expand_snippet(body: &str, clipboard: Option<&str>) -> String {
    let (date, time) = current_utc_date_time(now_epoch_secs());
    let datetime = format!("{date} {time}");
    let mut out = body
        .replace("{datetime}", &datetime)
        .replace("{date}", &date)
        .replace("{time}", &time)
        .replace("{clipboard}", clipboard.unwrap_or(""));
    while out.contains("{uuid}") {
        out = out.replacen("{uuid}", &generate_uuid_v4(), 1);
    }
    out
}

pub fn load_png_rgba(path: &std::path::Path) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, rgba, _, _) = load_png_rgba_scaled(path, 0)?;
    Some((w, h, rgba))
}

pub fn load_png_rgba_scaled(
    path: &std::path::Path,
    max_dim: u32,
) -> Option<(u32, u32, Vec<u8>, u32, u32)> {
    let mut reader = png::Decoder::new(std::fs::File::open(path).ok()?).read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let (ow, oh) = (info.width, info.height);
    if ow == 0 || oh == 0 {
        return None;
    }
    let bpp = match info.color_type {
        png::ColorType::Rgba => 4usize,
        png::ColorType::Rgb => 3usize,
        _ => return None,
    };
    let (tw, th) = if max_dim > 0 && (ow > max_dim || oh > max_dim) {
        if ow >= oh {
            (max_dim, ((oh as u64 * max_dim as u64) / ow as u64).max(1) as u32)
        } else {
            (((ow as u64 * max_dim as u64) / oh as u64).max(1) as u32, max_dim)
        }
    } else {
        (ow, oh)
    };
    let mut out = vec![0u8; (tw as usize) * (th as usize) * 4];
    for y in 0..th {
        let sy = ((y as u64 * oh as u64) / th as u64) as usize;
        for x in 0..tw {
            let sx = ((x as u64 * ow as u64) / tw as u64) as usize;
            let si = (sy * ow as usize + sx) * bpp;
            let di = ((y * tw + x) as usize) * 4;
            out[di] = bytes[si];
            out[di + 1] = bytes[si + 1];
            out[di + 2] = bytes[si + 2];
            out[di + 3] = if bpp == 4 { bytes[si + 3] } else { 255 };
        }
    }
    Some((tw, th, out, ow, oh))
}

pub fn format_image_meta(path: &std::path::Path, w: u32, h: u32) -> String {
    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let size_label = if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{bytes} B")
    };
    format!("{w} × {h} · PNG · {size_label}")
}

pub fn section_for_provider(provider_id: &str, badge: &str) -> &'static str {
    match provider_id {
        "calculator" => "Calculator",
        "apps" => "Applications",
        "windows_open" => "Open Windows",
        "window_commands" => "Window Management",
        "clipboard" => "Clipboard",
        "files" => "Files",
        "quicklinks" => if badge == "Snippet" { "Snippets" } else { "Quicklinks" },
        "ai_chat" => "AI",
        "scripts" => "Scripts",
        "system_commands" => if badge == "Command" || badge == "Settings" { "Commands" } else { "System" },
        "utilities" => "Utilities",
        _ => "Results",
    }
}

pub fn cleanup_files(paths: &[String]) {
    for p in paths {
        let _ = std::fs::remove_file(p);
    }
}

pub(crate) fn make_preview(text: &str) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(120).collect();
    if compact.chars().count() > 120 {
        out.push('…');
    }
    out
}

fn current_utc_date_time(secs: i64) -> (String, String) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (
        format!("{year:04}-{m:02}-{d:02}"),
        format!("{:02}:{:02}:{:02}", rem / 3600, (rem % 3600) / 60, rem % 60),
    )
}

fn generate_uuid_v4() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = UUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut seed = [0u8; 32];
    seed[..16].copy_from_slice(&nanos.to_le_bytes());
    seed[16..24].copy_from_slice(&seq.to_le_bytes());
    seed[24..28].copy_from_slice(&std::process::id().to_le_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&blake3::hash(&seed).as_bytes()[..16]);
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}
