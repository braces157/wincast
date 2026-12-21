use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, GlobalFree, HANDLE, HGLOBAL, HWND, POINT,
};
use windows::Win32::Graphics::Gdi::{BI_BITFIELDS, BITMAPV5HEADER};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::Shell::DROPFILES;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, SW_RESTORE,
    SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, HRESULT, w};

const ADMIN_PASTE_FALLBACK_MSG: &str = "Copied — press Ctrl+V (target window is Admin)";
const MAX_CLIPBOARD_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_CLIPBOARD_IMAGE_DIM: u32 = 16_384;
const MAX_CLIPBOARD_IMAGE_RGBA_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteResult {
    Pasted,
    CopiedAdminFallback(String),
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: Option<HWND>) -> Result<Self> {
        for attempt in 0..5 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Ok(Self);
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Err(anyhow!("failed to open Win32 clipboard"))
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

pub fn copy_text_to_clipboard(text: &str, ignore_monitor: bool) -> Result<()> {
    let bytes = clipboard_text_bytes(text)?;
    write_clipboard(
        vec![ClipboardPayload::prepare(CF_UNICODETEXT.0.into(), &bytes)?],
        ignore_monitor,
    )
}

fn clipboard_text_bytes(text: &str) -> Result<Vec<u8>> {
    // Count the terminating NUL in the same limit used by the reader.
    let units = text
        .encode_utf16()
        .take(MAX_CLIPBOARD_TEXT_BYTES / 2)
        .count();
    if units >= MAX_CLIPBOARD_TEXT_BYTES / 2 {
        return Err(anyhow!("UTF-16 clipboard text exceeds 2 MiB"));
    }
    Ok(text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect())
}

pub fn copy_image_to_clipboard(png_path: &Path, ignore_monitor: bool) -> Result<()> {
    let png_bytes =
        std::fs::read(png_path).with_context(|| format!("read image {}", png_path.display()))?;
    let mut formats = Vec::new();
    let mut first_err = None;
    let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if png_fmt != 0 {
        match ClipboardPayload::prepare(png_fmt, &png_bytes) {
            Ok(payload) => formats.push(payload),
            Err(err) => first_err = Some(err),
        }
    }
    if let Ok(dib) = png_bytes_to_dibv5(&png_bytes) {
        match ClipboardPayload::prepare(CF_DIBV5.0.into(), &dib) {
            Ok(payload) => formats.push(payload),
            Err(err) if first_err.is_none() => first_err = Some(err),
            Err(_) => {}
        }
    }
    if formats.is_empty() {
        return Err(first_err.unwrap_or_else(|| anyhow!("no clipboard image format prepared")));
    }
    write_clipboard(formats, ignore_monitor)
}

pub fn copy_files_to_clipboard(paths: &[PathBuf], ignore_monitor: bool) -> Result<()> {
    if paths.is_empty() {
        return Err(anyhow!("no files to copy to clipboard"));
    }
    let payload = ClipboardPayload::prepare(CF_HDROP.0.into(), &build_hdrop_payload(paths))?;
    write_clipboard(vec![payload], ignore_monitor)
}

pub fn copy_file_to_clipboard(path: &Path) -> Result<()> {
    copy_files_to_clipboard(&[path.to_path_buf()], false)
}

pub fn read_clipboard_text() -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
        return None;
    }
    let _clip = ClipboardGuard::open(crate::platform::message_loop::clipboard_owner_hwnd()).ok()?;
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }.ok()?;
    let hglobal = HGLOBAL(handle.0);
    let byte_len = unsafe { GlobalSize(hglobal) };
    if !(2..=MAX_CLIPBOARD_TEXT_BYTES).contains(&byte_len) {
        return None;
    }
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return None;
    }
    let u16_len = byte_len / size_of::<u16>();
    let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), u16_len) };
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..end]);
    let _ = unsafe { GlobalUnlock(hglobal) };
    Some(text)
}

pub fn is_current_process_elevated() -> bool {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let _guard = HandleGuard(token);
    token_is_elevated(token)
}

pub fn is_window_elevated(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid)) };
    if pid == 0 {
        return false;
    }
    let proc = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => HandleGuard(h),
        Err(err) => return err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0),
    };
    let mut token = HANDLE::default();
    match unsafe { OpenProcessToken(proc.0, TOKEN_QUERY, &mut token) } {
        Ok(()) => {
            let _token_guard = HandleGuard(token);
            token_is_elevated(token)
        }
        Err(err) => err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0),
    }
}

pub fn paste_text_to_window(text: &str, target_hwnd: isize) -> Result<PasteResult> {
    copy_text_to_clipboard(text, true)?;
    paste_clipboard_into_target(target_hwnd)
}

pub fn paste_image_to_window(png_path: &Path, target_hwnd: isize) -> Result<PasteResult> {
    copy_image_to_clipboard(png_path, true)?;
    paste_clipboard_into_target(target_hwnd)
}

pub fn paste_files_to_window(paths: &[PathBuf], target_hwnd: isize) -> Result<PasteResult> {
    copy_files_to_clipboard(paths, true)?;
    paste_clipboard_into_target(target_hwnd)
}

fn paste_clipboard_into_target(target_hwnd: isize) -> Result<PasteResult> {
    if target_hwnd == 0 {
        return Ok(PasteResult::Pasted);
    }
    if !is_current_process_elevated() && is_window_elevated(target_hwnd) {
        return Ok(PasteResult::CopiedAdminFallback(
            ADMIN_PASTE_FALLBACK_MSG.to_string(),
        ));
    }
    let hwnd = HWND(target_hwnd as *mut c_void);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    let focus_deadline = Instant::now() + Duration::from_millis(120);
    while Instant::now() < focus_deadline && unsafe { GetForegroundWindow() } != hwnd {
        std::thread::sleep(Duration::from_millis(5));
    }
    if unsafe { GetForegroundWindow() } != hwnd {
        return Ok(PasteResult::CopiedAdminFallback(
            "Copied — target window did not take focus; press Ctrl+V".to_string(),
        ));
    }
    let mod_deadline = Instant::now() + Duration::from_millis(80);
    while Instant::now() < mod_deadline && any_modifier_down() {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(10));
    if unsafe { GetForegroundWindow() } != hwnd {
        return Ok(PasteResult::CopiedAdminFallback(
            "Copied — target window lost focus; press Ctrl+V".to_string(),
        ));
    }
    if any_modifier_down() {
        return Ok(PasteResult::CopiedAdminFallback(
            "Copied — modifier key is still held; press Ctrl+V".to_string(),
        ));
    }
    if !send_ctrl_v() {
        return Ok(PasteResult::CopiedAdminFallback(
            "Copied — could not inject Ctrl+V; press Ctrl+V".to_string(),
        ));
    }
    Ok(PasteResult::Pasted)
}

fn any_modifier_down() -> bool {
    [VK_MENU, VK_SHIFT, VK_CONTROL, VK_LWIN, VK_RWIN]
        .iter()
        .any(|vk| (unsafe { GetAsyncKeyState(i32::from(vk.0)) } as u16 & 0x8000) != 0)
}

fn send_ctrl_v() -> bool {
    inject_ctrl_v(|inputs| unsafe { SendInput(inputs, size_of::<INPUT>() as i32) as usize })
}

fn inject_ctrl_v(mut send: impl FnMut(&[INPUT]) -> usize) -> bool {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                ..Default::default()
            },
        },
    };
    let inputs = [
        key(VK_CONTROL, false),
        key(VK_V, false),
        key(VK_V, true),
        key(VK_CONTROL, true),
    ];
    // The inserted prefix determines which keys are still down.
    let releases = match send(&inputs) {
        4 => return true,
        1 | 3 => &inputs[3..],
        2 => &inputs[2..],
        _ => return false,
    };
    let released = send(releases);
    // If cleanup itself is partial, attempt each remaining release once.
    for key in releases.iter().skip(released) {
        send(std::slice::from_ref(key));
    }
    false
}

fn token_is_elevated(token: HANDLE) -> bool {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

struct ClipboardPayload {
    format: u32,
    memory: HGLOBAL,
}

impl ClipboardPayload {
    fn prepare(format: u32, data: &[u8]) -> Result<Self> {
        if format == 0 || data.is_empty() {
            return Err(anyhow!("invalid clipboard format or empty payload"));
        }
        let memory =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len()) }.context("GlobalAlloc failed")?;
        let payload = Self { format, memory };
        let ptr = unsafe { GlobalLock(memory) };
        if ptr.is_null() {
            return Err(anyhow!("GlobalLock returned null"));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
            let _ = GlobalUnlock(memory);
        }
        Ok(payload)
    }

    fn publish(self) -> Result<()> {
        unsafe { SetClipboardData(self.format, Some(HANDLE(self.memory.0))) }
            .with_context(|| format!("SetClipboardData({}) failed", self.format))?;
        // Ownership transfers to the system only on success.
        std::mem::forget(self);
        Ok(())
    }
}

impl Drop for ClipboardPayload {
    fn drop(&mut self) {
        let _ = unsafe { GlobalFree(Some(self.memory)) };
    }
}

fn write_clipboard(formats: Vec<ClipboardPayload>, ignore_monitor: bool) -> Result<()> {
    if formats.is_empty() {
        return Err(anyhow!("no clipboard format available"));
    }
    let marker = if ignore_monitor {
        let format = unsafe { RegisterClipboardFormatW(w!("WincastIgnore")) };
        Some(ClipboardPayload::prepare(format, &[1])?)
    } else {
        None
    };
    let owner = crate::platform::message_loop::clipboard_owner_hwnd()
        .ok_or_else(|| anyhow!("clipboard owner unavailable"))?;
    let _clip = ClipboardGuard::open(Some(owner))?;
    if crate::platform::message_loop::clipboard_owner_hwnd() != Some(owner)
        || !unsafe { IsWindow(Some(owner)) }.as_bool()
    {
        return Err(anyhow!("clipboard owner closed"));
    }
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
    // Never publish private content if its exclusion marker failed.
    if let Some(marker) = marker {
        marker.publish()?;
    }
    publish_formats(formats.into_iter().map(ClipboardPayload::publish))
}

fn publish_formats(results: impl Iterator<Item = Result<()>>) -> Result<()> {
    // Try every representation. A consumer may only support the second one.
    results
        .reduce(|a, b| a.or(b))
        .unwrap_or_else(|| Err(anyhow!("no clipboard format available")))
}

fn build_hdrop_payload(paths: &[PathBuf]) -> Vec<u8> {
    let mut wide: Vec<u16> = Vec::new();
    for path in paths {
        wide.extend(path.as_os_str().encode_wide());
        wide.push(0u16);
    }
    wide.push(0u16);
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    let mut out = Vec::with_capacity(size_of::<DROPFILES>() + wide.len() * 2);
    let hdr = unsafe {
        std::slice::from_raw_parts(
            (&header as *const DROPFILES).cast::<u8>(),
            size_of::<DROPFILES>(),
        )
    };
    out.extend_from_slice(hdr);
    for unit in wide {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn png_bytes_to_dibv5(png_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(png_bytes);
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::ALPHA | png::Transformations::STRIP_16,
    );
    let mut reader = decoder.read_info()?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width == 0
        || height == 0
        || width > MAX_CLIPBOARD_IMAGE_DIM
        || height > MAX_CLIPBOARD_IMAGE_DIM
    {
        return Err(anyhow!(
            "PNG dimensions {width}x{height} exceed clipboard limits"
        ));
    }
    let max_rgba_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| anyhow!("PNG dimensions overflow"))?;
    if max_rgba_len > MAX_CLIPBOARD_IMAGE_RGBA_BYTES {
        return Err(anyhow!("PNG pixel buffer exceeds clipboard limit"));
    }
    let output_size = reader.output_buffer_size();
    if output_size == 0 || output_size > max_rgba_len {
        return Err(anyhow!("PNG output buffer size is invalid"));
    }
    let mut buf = vec![0u8; output_size];
    let info = reader.next_frame(&mut buf)?;
    if info.bit_depth != png::BitDepth::Eight {
        return Err(anyhow!("unsupported PNG bit depth: {:?}", info.bit_depth));
    }
    let raw = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize)
        .checked_mul(info.height as usize)
        .ok_or_else(|| anyhow!("PNG dimensions overflow"))?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            if raw.len() != pixel_count.saturating_mul(4) {
                return Err(anyhow!("PNG RGBA buffer size mismatch"));
            }
            raw.to_vec()
        }
        png::ColorType::Rgb => {
            if raw.len() != pixel_count.saturating_mul(3) {
                return Err(anyhow!("PNG RGB buffer size mismatch"));
            }
            raw.as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect()
        }
        png::ColorType::GrayscaleAlpha => {
            if raw.len() != pixel_count.saturating_mul(2) {
                return Err(anyhow!("PNG grayscale+alpha buffer size mismatch"));
            }
            raw.as_chunks::<2>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[0], p[0], p[1]])
                .collect()
        }
        png::ColorType::Grayscale => {
            if raw.len() != pixel_count {
                return Err(anyhow!("PNG grayscale buffer size mismatch"));
            }
            raw.iter().flat_map(|&g| [g, g, g, 255]).collect()
        }
        other => return Err(anyhow!("unsupported PNG color type: {other:?}")),
    };
    let expected_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| anyhow!("PNG dimensions overflow"))?;
    if rgba.len() != expected_len {
        return Err(anyhow!("decoded PNG buffer size mismatch"));
    }
    let dib = build_dibv5_from_rgba(info.width, info.height, &rgba);
    if dib.is_empty() {
        return Err(anyhow!("failed to build DIBV5 clipboard payload"));
    }
    Ok(dib)
}

fn build_dibv5_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let Some(pixel_bytes) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return Vec::new();
    };
    if pixel_bytes == 0 || rgba.len() != pixel_bytes {
        return Vec::new();
    }
    let pixel_bytes_u32 = u32::try_from(pixel_bytes).unwrap_or(u32::MAX);
    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: width as i32,
        bV5Height: -(height as i32),
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: pixel_bytes_u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: 0x7352_4742,
        ..Default::default()
    };
    let Some(capacity) = size_of::<BITMAPV5HEADER>().checked_add(pixel_bytes) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(capacity);
    let hdr = unsafe {
        std::slice::from_raw_parts(
            (&header as *const BITMAPV5HEADER).cast::<u8>(),
            size_of::<BITMAPV5HEADER>(),
        )
    };
    out.extend_from_slice(hdr);
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdrop_payload_has_header_and_double_null_utf16() {
        let payload = build_hdrop_payload(&[PathBuf::from(r"C:\test\a.txt")]);
        assert!(payload.len() > size_of::<DROPFILES>() + 4);
        assert_eq!(&payload[payload.len() - 4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn hdrop_multi_file_payload_layout() {
        let paths = vec![
            PathBuf::from(r"C:\test\a.txt"),
            PathBuf::from(r"D:\docs\report final.pdf"),
        ];
        let payload = build_hdrop_payload(&paths);
        let hdr_len = size_of::<DROPFILES>();
        assert_eq!(
            u32::from_le_bytes(payload[0..4].try_into().unwrap()) as usize,
            hdr_len
        );
        assert_eq!(i32::from_le_bytes(payload[16..20].try_into().unwrap()), 1);

        let units: Vec<u16> = payload[hdr_len..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let expected: Vec<u16> = r"C:\test\a.txt"
            .encode_utf16()
            .chain([0])
            .chain(r"D:\docs\report final.pdf".encode_utf16())
            .chain([0, 0])
            .collect();
        assert_eq!(units, expected);
    }

    #[test]
    fn dibv5_header_and_bgra_swizzle() {
        let dib = build_dibv5_from_rgba(1, 1, &[10, 20, 30, 255]);
        assert_eq!(dib.len(), size_of::<BITMAPV5HEADER>() + 4);
        assert_eq!(&dib[size_of::<BITMAPV5HEADER>()..], &[30, 20, 10, 255]);
    }

    #[test]
    fn png_16bit_grayscale_converts_to_dibv5_rgba() {
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 2, 1);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Sixteen);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0x12, 0x34, 0x56, 0x78]).unwrap();
            writer.finish().unwrap();
        }
        let dib = png_bytes_to_dibv5(&png_bytes).unwrap();
        assert_eq!(dib.len(), size_of::<BITMAPV5HEADER>() + 8);
        assert_eq!(
            &dib[size_of::<BITMAPV5HEADER>()..],
            &[0x12, 0x12, 0x12, 255, 0x56, 0x56, 0x56, 255]
        );
    }

    #[test]
    fn clipboard_publication_requires_content() {
        let failed = || Err(anyhow!("failed"));
        assert!(publish_formats(std::iter::empty()).is_err());
        assert!(publish_formats([failed(), failed()].into_iter()).is_err());
        assert!(publish_formats([failed(), Ok(())].into_iter()).is_ok());
        assert!(publish_formats([Ok(()), failed()].into_iter()).is_ok());
        assert!(write_clipboard(vec![], true).is_err());
    }

    #[test]
    fn clipboard_text_limit_includes_terminator() {
        let mut text = "x".repeat(MAX_CLIPBOARD_TEXT_BYTES / 2 - 1);
        assert_eq!(
            clipboard_text_bytes(&text).unwrap().len(),
            MAX_CLIPBOARD_TEXT_BYTES
        );
        text.push('🚀');
        assert!(clipboard_text_bytes(&text).is_err());
    }

    #[test]
    fn input_partial_cleanup_matrix() {
        for (sent, expected) in [
            (0, vec![]),
            (1, vec![VK_CONTROL]),
            (2, vec![VK_V, VK_CONTROL]),
            (3, vec![VK_CONTROL]),
            (4, vec![]),
        ] {
            let mut calls = 0;
            let mut cleanup = Vec::new();
            let ok = inject_ctrl_v(|inputs| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(inputs.len(), 4);
                    return sent;
                }
                for input in inputs {
                    let key = unsafe { input.Anonymous.ki };
                    assert_eq!(key.dwFlags, KEYEVENTF_KEYUP);
                    cleanup.push(key.wVk);
                }
                inputs.len()
            });
            assert_eq!(ok, sent == 4);
            assert_eq!(cleanup, expected);
        }
    }

    #[test]
    fn partial_cleanup_retries_only_unreleased_keys() {
        let mut counts = [2, 1, 1].into_iter();
        let mut keys = Vec::new();
        assert!(!inject_ctrl_v(|batch| {
            keys.push(
                batch
                    .iter()
                    .map(|input| unsafe { input.Anonymous.ki.wVk })
                    .collect::<Vec<_>>(),
            );
            counts.next().unwrap()
        }));
        assert_eq!(keys[1], [VK_V, VK_CONTROL]);
        assert_eq!(keys[2], [VK_CONTROL]);
    }
}
