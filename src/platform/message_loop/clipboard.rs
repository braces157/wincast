use super::clipboard_decode::{
    decode_dropfiles_clipboard, decode_utf16_clipboard_text, decode_utf16_string,
};
use super::image_encoder::{ClipboardImageJob, ImageEncoder};
use super::{LoopState, PlatformEvent};
use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HGLOBAL, HWND, SetLastError,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardOwner, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetTimer,
};
use windows::core::{HRESULT, PWSTR, w};

pub(super) const CLIPBOARD_TIMER_ID: usize = 1;
pub(super) const CLIPBOARD_DEBOUNCE_MS: u32 = 80;

const MAX_CLIPBOARD_RETRIES: u8 = 2;
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_CLIPBOARD_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_CLIPBOARD_FILES_BYTES: usize = 2 * 1024 * 1024;

pub(super) struct ClipFormats {
    exclude_monitor: u32,
    viewer_ignore: u32,
    wincast_ignore: u32,
    can_include_history: u32,
    png: u32,
}

impl ClipFormats {
    pub(super) fn register() -> Self {
        unsafe {
            Self {
                exclude_monitor: RegisterClipboardFormatW(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )),
                viewer_ignore: RegisterClipboardFormatW(w!("ClipboardViewerIgnore")),
                wincast_ignore: RegisterClipboardFormatW(w!("WincastIgnore")),
                can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                png: RegisterClipboardFormatW(w!("PNG")),
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ClipboardMonitor {
    pub(super) mode: MonitorMode,
    pub(super) last_seq: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum MonitorMode {
    Paused,
    Idle,
    Retrying { count: u8 },
}

impl ClipboardMonitor {
    pub(super) fn should_read(&self, seq: u32) -> bool {
        self.mode != MonitorMode::Paused && (seq == 0 || seq != self.last_seq)
    }

    pub(super) fn success(&mut self, seq: u32) {
        self.last_seq = seq;
        self.mode = MonitorMode::Idle;
    }

    pub(super) fn retry(&mut self) -> bool {
        let count = match self.mode {
            MonitorMode::Paused => return false,
            MonitorMode::Idle => 0,
            MonitorMode::Retrying { count } if count < MAX_CLIPBOARD_RETRIES => count,
            MonitorMode::Retrying { .. } => return false,
        };
        self.mode = MonitorMode::Retrying { count: count + 1 };
        true
    }
}

enum ClipboardReadError {
    Busy,
}

enum RawClipboardData {
    Files {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
    Utf16Text {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
    Png {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
    Dib {
        bytes: Vec<u8>,
        source_app: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClipboardFormatChoice {
    Files,
    Text,
    Png,
    DibV5,
    Dib,
}

fn is_empty_or_single_line_url_or_path(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    let lower = unquoted.to_ascii_lowercase();
    let is_url = (lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("data:")
        || lower.starts_with("ftp://"))
        && !unquoted.chars().any(char::is_whitespace);
    if is_url {
        return true;
    }
    let bytes = unquoted.as_bytes();
    let is_drive_path = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc_path = unquoted.starts_with(r"\\");
    is_drive_path || is_unc_path
}

pub(super) fn choose_clipboard_format(
    has_files: bool,
    has_text: bool,
    has_png: bool,
    has_dibv5: bool,
    has_dib: bool,
    peeked_text: Option<&str>,
) -> Option<ClipboardFormatChoice> {
    if has_files {
        return Some(ClipboardFormatChoice::Files);
    }
    if has_text && has_png {
        if peeked_text.is_some_and(is_empty_or_single_line_url_or_path) {
            return Some(ClipboardFormatChoice::Png);
        }
        return Some(ClipboardFormatChoice::Text);
    }
    if has_text {
        Some(ClipboardFormatChoice::Text)
    } else if has_png {
        Some(ClipboardFormatChoice::Png)
    } else if has_dibv5 {
        Some(ClipboardFormatChoice::DibV5)
    } else if has_dib {
        Some(ClipboardFormatChoice::Dib)
    } else {
        None
    }
}

pub(super) fn handle_debounced_clipboard(hwnd: HWND, state: &LoopState) {
    let seq = unsafe { GetClipboardSequenceNumber() };
    if !state.monitor.get().should_read(seq) {
        return;
    }
    let capture_epoch = state.clear_epoch.load(Ordering::Acquire);
    let snapshot = snapshot_clipboard(hwnd, &state.formats);
    let mut monitor = state.monitor.get();
    if !monitor.should_read(seq) {
        return;
    }
    match snapshot {
        Ok(raw_opt) => {
            monitor.success(seq);
            state.monitor.set(monitor);
            if let Some(raw) = raw_opt
                && capture_epoch == state.clear_epoch.load(Ordering::Acquire)
            {
                dispatch_clipboard_data(
                    raw,
                    capture_epoch,
                    Arc::clone(&state.on_event),
                    &state.image_encoder,
                );
            }
        }
        Err(ClipboardReadError::Busy) => {
            if monitor.retry() {
                state.monitor.set(monitor);
                unsafe { SetTimer(Some(hwnd), CLIPBOARD_TIMER_ID, CLIPBOARD_DEBOUNCE_MS, None) };
            }
        }
    }
}

fn snapshot_clipboard(
    hwnd: HWND,
    fmts: &ClipFormats,
) -> std::result::Result<Option<RawClipboardData>, ClipboardReadError> {
    if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
        return Err(ClipboardReadError::Busy);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }
    let _guard = Guard;

    if should_ignore_clipboard(fmts) {
        return Ok(None);
    }

    // A known owner that cannot be identified might be excluded. Do not
    // attribute its content to an unrelated foreground process.
    let Some(app) = resolve_clipboard_source_app() else {
        return Ok(None);
    };
    let source_app = Some(app);
    let has_files = is_format_present(CF_HDROP.0 as u32);
    let has_text = is_format_present(CF_UNICODETEXT.0 as u32);
    let has_png = fmts.png != 0 && is_format_present(fmts.png);
    let has_dibv5 = is_format_present(CF_DIBV5.0 as u32);
    let has_dib = is_format_present(CF_DIB.0 as u32);

    let (peeked_raw, peeked_str) = if !has_files && has_text && has_png {
        let raw = read_clipboard_bytes(CF_UNICODETEXT.0 as u32, MAX_CLIPBOARD_TEXT_BYTES);
        let decoded = raw.as_deref().map(decode_utf16_string).unwrap_or_default();
        (raw, Some(decoded))
    } else {
        (None, None)
    };

    match choose_clipboard_format(
        has_files,
        has_text,
        has_png,
        has_dibv5,
        has_dib,
        peeked_str.as_deref(),
    ) {
        Some(ClipboardFormatChoice::Files) => Ok(read_clipboard_bytes(
            CF_HDROP.0 as u32,
            MAX_CLIPBOARD_FILES_BYTES,
        )
        .map(|bytes| RawClipboardData::Files { bytes, source_app })),
        Some(ClipboardFormatChoice::Text) => {
            if let Some(bytes) = peeked_raw
                .or_else(|| read_clipboard_bytes(CF_UNICODETEXT.0 as u32, MAX_CLIPBOARD_TEXT_BYTES))
            {
                return Ok(Some(RawClipboardData::Utf16Text { bytes, source_app }));
            }
            if has_png
                && let Some(bytes) = read_clipboard_bytes(fmts.png, MAX_CLIPBOARD_IMAGE_BYTES)
            {
                return Ok(Some(RawClipboardData::Png { bytes, source_app }));
            }
            Ok(None)
        }
        Some(ClipboardFormatChoice::Png) => {
            Ok(read_clipboard_bytes(fmts.png, MAX_CLIPBOARD_IMAGE_BYTES)
                .map(|bytes| RawClipboardData::Png { bytes, source_app }))
        }
        Some(ClipboardFormatChoice::DibV5) => {
            if let Some(bytes) = read_clipboard_bytes(CF_DIBV5.0 as u32, MAX_CLIPBOARD_IMAGE_BYTES)
            {
                return Ok(Some(RawClipboardData::Dib { bytes, source_app }));
            }
            if has_dib
                && let Some(bytes) =
                    read_clipboard_bytes(CF_DIB.0 as u32, MAX_CLIPBOARD_IMAGE_BYTES)
            {
                return Ok(Some(RawClipboardData::Dib { bytes, source_app }));
            }
            Ok(None)
        }
        Some(ClipboardFormatChoice::Dib) => Ok(read_clipboard_bytes(
            CF_DIB.0 as u32,
            MAX_CLIPBOARD_IMAGE_BYTES,
        )
        .map(|bytes| RawClipboardData::Dib { bytes, source_app })),
        None => Ok(None),
    }
}

fn dispatch_clipboard_data(
    raw: RawClipboardData,
    capture_epoch: u64,
    on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>,
    image_encoder: &ImageEncoder,
) {
    match raw {
        RawClipboardData::Files { bytes, source_app } => {
            if let Some(ev) = decode_dropfiles_clipboard(&bytes, source_app, capture_epoch) {
                on_event(ev);
            }
        }
        RawClipboardData::Utf16Text { bytes, source_app } => {
            if let Some(ev) = decode_utf16_clipboard_text(&bytes, source_app, capture_epoch) {
                on_event(ev);
            }
        }
        RawClipboardData::Png { bytes, source_app } => {
            image_encoder.submit(ClipboardImageJob::Png {
                bytes,
                source_app,
                capture_epoch,
            });
        }
        RawClipboardData::Dib { bytes, source_app } => {
            image_encoder.submit(ClipboardImageJob::Dib {
                bytes,
                source_app,
                capture_epoch,
            });
        }
    }
}

fn resolve_clipboard_source_app() -> Option<String> {
    // The windows binding reports a null owner as Err even when Win32
    // supplies no error. Clear the thread error first to distinguish the two.
    let owner = unsafe {
        SetLastError(ERROR_SUCCESS);
        GetClipboardOwner().map_err(|error| error.code())
    };
    identify_source(
        owner,
        || unsafe { GetForegroundWindow() },
        window_process_stem,
    )
}

pub(super) fn identify_source(
    owner: Result<HWND, HRESULT>,
    foreground: impl FnOnce() -> HWND,
    identify: impl FnOnce(HWND) -> Option<String>,
) -> Option<String> {
    let hwnd = match owner {
        Ok(hwnd) => hwnd,
        Err(HRESULT(0)) => foreground(),
        Err(_) => return None,
    };
    if hwnd.is_invalid() {
        return None;
    }
    identify(hwnd)
}

fn window_process_stem(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let path = query_process_path(|buf| {
        let mut len = buf.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .map(|()| len as usize)
        .map_err(|err| err.code())
    });
    let _ = unsafe { CloseHandle(handle) };
    let stem = Path::new(&path?).file_stem()?.to_str()?.to_owned();
    (!stem.is_empty()).then_some(stem)
}

pub(super) fn query_process_path(
    mut query: impl FnMut(&mut [u16]) -> Result<usize, HRESULT>,
) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    loop {
        match query(&mut buf) {
            Ok(len) => return String::from_utf16(buf.get(..len)?).ok(),
            Err(code)
                if code == HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0)
                    && buf.len() < 32768 =>
            {
                buf.resize(buf.len() * 2, 0);
            }
            Err(_) => return None,
        }
    }
}

fn should_ignore_clipboard(fmts: &ClipFormats) -> bool {
    [
        fmts.exclude_monitor,
        fmts.viewer_ignore,
        fmts.wincast_ignore,
    ]
    .iter()
    .any(|&f| f != 0 && is_format_present(f))
        || (fmts.can_include_history != 0
            && is_format_present(fmts.can_include_history)
            && read_clipboard_bytes(fmts.can_include_history, 16)
                .is_some_and(|b| b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0))
}

fn is_format_present(fmt: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(fmt).is_ok() }
}

fn read_clipboard_bytes(fmt: u32, max_bytes: usize) -> Option<Vec<u8>> {
    let hglobal = HGLOBAL(unsafe { GetClipboardData(fmt) }.ok()?.0);
    let len = unsafe { GlobalSize(hglobal) };
    if len == 0 || len > max_bytes {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return None;
    }
    let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec() };
    let _ = unsafe { GlobalUnlock(hglobal) };
    Some(data)
}
