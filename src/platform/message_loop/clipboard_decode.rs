use super::PlatformEvent;
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::Win32::UI::Shell::DROPFILES;

const CP_ACP: u32 = 0;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: i32,
        lp_wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;
}

pub(super) fn decode_utf16_string(raw: &[u8]) -> String {
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

pub(super) fn decode_utf16_clipboard_text(
    raw: &[u8],
    source_app: Option<String>,
    capture_epoch: u64,
) -> Option<PlatformEvent> {
    let text = decode_utf16_string(raw);
    if text.trim().is_empty() {
        return None;
    }
    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
    Some(PlatformEvent::ClipboardText {
        hash,
        text,
        source_app,
        capture_epoch,
    })
}

pub(super) fn parse_dropfiles_payload(raw: &[u8]) -> Vec<PathBuf> {
    if raw.len() < size_of::<DROPFILES>() {
        return Vec::new();
    }
    let p_files = u32::from_le_bytes(raw[0..4].try_into().unwrap_or([0; 4])) as usize;
    let f_wide = i32::from_le_bytes(raw[16..20].try_into().unwrap_or([0; 4])) != 0;
    if p_files < size_of::<DROPFILES>() || p_files >= raw.len() {
        return Vec::new();
    }
    let data = &raw[p_files..];
    let mut paths = Vec::new();
    if f_wide {
        let mut current = Vec::new();
        for chunk in data.as_chunks::<2>().0 {
            let unit = u16::from_le_bytes(*chunk);
            if unit == 0 {
                if current.is_empty() {
                    break;
                }
                paths.push(PathBuf::from(OsString::from_wide(&current)));
                current.clear();
            } else {
                current.push(unit);
            }
        }
        if !current.is_empty() {
            paths.push(PathBuf::from(OsString::from_wide(&current)));
        }
    } else {
        for part in data.split(|&b| b == 0) {
            if part.is_empty() {
                break;
            }
            if let Some(s) = decode_ansi_path(part)
                && !s.is_empty()
            {
                paths.push(PathBuf::from(s));
            }
        }
    }
    paths
}

fn decode_ansi_path(part: &[u8]) -> Option<OsString> {
    if part.is_empty() {
        return None;
    }
    let len = i32::try_from(part.len()).ok()?;
    // SAFETY: `part` is a valid byte slice and `MultiByteToWideChar` only reads `len` bytes.
    let needed =
        unsafe { MultiByteToWideChar(CP_ACP, 0, part.as_ptr(), len, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` has room for the required UTF-16 code units returned by the sizing call.
    let written =
        unsafe { MultiByteToWideChar(CP_ACP, 0, part.as_ptr(), len, wide.as_mut_ptr(), needed) };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    Some(OsString::from_wide(&wide))
}

fn hash_file_paths(paths: &[PathBuf]) -> String {
    let mut hasher = blake3::Hasher::new();
    // NUL cannot appear in CF_UNICODETEXT payloads, preventing cross-kind hash collisions.
    hasher.update(b"files:\0");
    for (i, path) in paths.iter().enumerate() {
        if i > 0 {
            hasher.update(b"\n");
        }
        let normalized = path.to_string_lossy().replace('/', "\\").to_lowercase();
        hasher.update(normalized.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

pub(super) fn decode_dropfiles_clipboard(
    raw: &[u8],
    source_app: Option<String>,
    capture_epoch: u64,
) -> Option<PlatformEvent> {
    let paths = parse_dropfiles_payload(raw);
    if paths.is_empty() {
        return None;
    }
    let hash = hash_file_paths(&paths);
    Some(PlatformEvent::ClipboardFiles {
        hash,
        paths,
        source_app,
        capture_epoch,
    })
}
