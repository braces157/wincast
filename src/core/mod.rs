pub mod engine;
pub mod settings;
pub mod storage;
pub mod types;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const FRECENCY_LAMBDA: f64 = 0.05;
static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn decay_score(launches: i64, last_used_epoch: i64, now_epoch: i64) -> f64 {
    let delta_days = (now_epoch.saturating_sub(last_used_epoch).max(0) as f64) / 86_400.0;
    (launches.max(0) as f64) * (-FRECENCY_LAMBDA * delta_days).exp()
}

pub fn url_encode_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

pub fn expand_quicklink(template: &str, query: &str) -> String {
    template.replace("{query}", &url_encode_component(query))
}

pub fn expand_snippet(body: &str, clipboard: Option<&str>) -> String {
    let mut out = String::with_capacity(body.len());
    let mut date_time: Option<(String, String)> = None;
    let mut rest = body;
    while let Some(pos) = rest.find('{') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("{datetime}") {
            let (date, time) =
                date_time.get_or_insert_with(|| current_utc_date_time(now_epoch_secs()));
            out.push_str(date);
            out.push(' ');
            out.push_str(time);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{date}") {
            let (date, _) =
                date_time.get_or_insert_with(|| current_utc_date_time(now_epoch_secs()));
            out.push_str(date);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{time}") {
            let (_, time) =
                date_time.get_or_insert_with(|| current_utc_date_time(now_epoch_secs()));
            out.push_str(time);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{clipboard}") {
            out.push_str(clipboard.unwrap_or(""));
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{uuid}") {
            out.push_str(&generate_uuid_v4());
            rest = after;
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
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
    const MAX_DIM: u32 = 16_384;
    const MAX_RGBA_BYTES: u64 = 128 * 1024 * 1024;
    const MAX_OUTPUT_BUFFER: usize = 256 * 1024 * 1024;

    let mut decoder = png::Decoder::new(std::fs::File::open(path).ok()?);
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::ALPHA | png::Transformations::STRIP_16,
    );
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = {
        let header = reader.info();
        (header.width, header.height)
    };
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return None;
    }
    if u64::from(width) * u64::from(height) * 4 > MAX_RGBA_BYTES {
        return None;
    }
    let output_size = reader.output_buffer_size();
    if output_size > MAX_OUTPUT_BUFFER {
        return None;
    }
    let mut buf = vec![0; output_size];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let (ow, oh) = (info.width, info.height);
    if ow == 0 || oh == 0 {
        return None;
    }
    let frame_len = info.buffer_size();
    let no_resize = max_dim == 0 || ow.max(oh) <= max_dim;
    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate(frame_len);
            buf
        }
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((ow as usize) * (oh as usize) * 4);
            for px in buf[..frame_len].as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((ow as usize) * (oh as usize) * 4);
            for &g in &buf[..frame_len] {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((ow as usize) * (oh as usize) * 4);
            for px in buf[..frame_len].as_chunks::<2>().0 {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        _ => return None,
    };
    if no_resize {
        return Some((ow, oh, rgba, ow, oh));
    }
    let icon = crate::platform::icons::RgbaIcon {
        width: ow,
        height: oh,
        rgba,
    };
    let scaled = crate::platform::icons::resample_rgba_lanczos3(&icon, max_dim, false);
    Some((scaled.width, scaled.height, scaled.rgba, ow, oh))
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
        "kill_process" => "Running Processes",
        "smart_paste" => "Smart Paste",
        "clipboard" => "Clipboard",
        "files" => "Files",
        "quicklinks" => {
            if badge == "Snippet" {
                "Snippets"
            } else {
                "Quicklinks"
            }
        }
        "ai_chat" => "AI",
        "scripts" => "Scripts",
        "system_commands" => {
            if badge == "Command" || badge == "Settings" {
                "Commands"
            } else {
                "System"
            }
        }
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
    const MAX_CHARS: usize = 120;
    let mut out = String::with_capacity(MAX_CHARS * 4 + 4);
    let mut written = 0usize;
    let mut truncated = false;
    'words: for word in text.split_whitespace() {
        if written > 0 {
            if written == MAX_CHARS {
                truncated = true;
                break;
            }
            out.push(' ');
            written += 1;
        }
        for ch in word.chars() {
            if written == MAX_CHARS {
                truncated = true;
                break 'words;
            }
            out.push(ch);
            written += 1;
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    // Hinnant's algorithm starts each year in March so leap days fall at the end.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m, d)
}

fn current_utc_date_time(secs: i64) -> (String, String) {
    let (year, m, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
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
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}
