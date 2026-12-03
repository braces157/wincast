use std::ffi::c_void;
use std::mem::size_of;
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
    VIRTUAL_KEY, VK_CONTROL, VK_MENU, VK_SHIFT, VK_V,
};
use windows::Win32::UI::Shell::DROPFILES;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SW_RESTORE, SetForegroundWindow,
    ShowWindow,
};
use windows::core::{BOOL, HRESULT, w};

const ADMIN_PASTE_FALLBACK_MSG: &str = "Copied — press Ctrl+V (target window is Admin)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteResult {
    Pasted,
    CopiedAdminFallback(String),
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self> {
        let owner = crate::platform::message_loop::clipboard_owner_hwnd();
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
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
    let _clip = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
    set_clipboard_bytes(CF_UNICODETEXT.0 as u32, bytes)?;
    if ignore_monitor {
        set_wincast_ignore_marker()?;
    }
    Ok(())
}

pub fn copy_image_to_clipboard(png_path: &Path, ignore_monitor: bool) -> Result<()> {
    let png_bytes =
        std::fs::read(png_path).with_context(|| format!("read image {}", png_path.display()))?;
    let dib_bytes = png_bytes_to_dibv5(&png_bytes).ok();

    let _clip = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;

    let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if png_fmt != 0 {
        set_clipboard_bytes(png_fmt, &png_bytes)?;
    }
    if let Some(dib) = dib_bytes {
        let _ = set_clipboard_bytes(CF_DIBV5.0 as u32, &dib);
    }
    if ignore_monitor {
        set_wincast_ignore_marker()?;
    }
    Ok(())
}

pub fn copy_files_to_clipboard(paths: &[PathBuf], ignore_monitor: bool) -> Result<()> {
    if paths.is_empty() {
        return Err(anyhow!("no files to copy to clipboard"));
    }
    let payload = build_hdrop_payload(paths);
    let _clip = ClipboardGuard::open()?;
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
    set_clipboard_bytes(CF_HDROP.0 as u32, &payload)?;
    if ignore_monitor {
        set_wincast_ignore_marker()?;
    }
    Ok(())
}

pub fn copy_file_to_clipboard(path: &Path) -> Result<()> {
    copy_files_to_clipboard(&[path.to_path_buf()], false)
}

pub fn read_clipboard_text() -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
        return None;
    }
    let _clip = ClipboardGuard::open().ok()?;
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }.ok()?;
    let hglobal = HGLOBAL(handle.0);
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        return None;
    }
    let u16_len = unsafe { GlobalSize(hglobal) } / size_of::<u16>();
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
    let mod_deadline = Instant::now() + Duration::from_millis(80);
    while Instant::now() < mod_deadline && any_modifier_down() {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(10));
    send_ctrl_v();
    Ok(PasteResult::Pasted)
}

fn any_modifier_down() -> bool {
    [VK_MENU, VK_SHIFT, VK_CONTROL]
        .iter()
        .any(|vk| (unsafe { GetAsyncKeyState(i32::from(vk.0)) } as u16 & 0x8000) != 0)
}

fn send_ctrl_v() {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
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
    let _ = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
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

fn set_wincast_ignore_marker() -> Result<()> {
    let fmt = unsafe { RegisterClipboardFormatW(w!("WincastIgnore")) };
    if fmt != 0 {
        set_clipboard_bytes(fmt, &[1u8])?;
    }
    Ok(())
}

fn set_clipboard_bytes(format: u32, data: &[u8]) -> Result<()> {
    let hglobal = unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) }
        .context("GlobalAlloc failed")?;
    let ptr = unsafe { GlobalLock(hglobal) };
    if ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(hglobal)) };
        return Err(anyhow!("GlobalLock returned null"));
    }
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
        let _ = GlobalUnlock(hglobal);
    }
    if let Err(err) = unsafe { SetClipboardData(format, Some(HANDLE(hglobal.0))) } {
        let _ = unsafe { GlobalFree(Some(hglobal)) };
        return Err(anyhow!("SetClipboardData({format}) failed: {err}"));
    }
    Ok(())
}

fn build_hdrop_payload(paths: &[PathBuf]) -> Vec<u8> {
    let mut wide: Vec<u16> = Vec::new();
    for path in paths {
        wide.extend(path.as_os_str().to_string_lossy().encode_utf16());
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
        std::slice::from_raw_parts((&header as *const DROPFILES).cast::<u8>(), size_of::<DROPFILES>())
    };
    out.extend_from_slice(hdr);
    for unit in wide {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn png_bytes_to_dibv5(png_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(png_bytes);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            raw.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
        }
        png::ColorType::GrayscaleAlpha => {
            raw.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        png::ColorType::Grayscale => raw.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        other => return Err(anyhow!("unsupported PNG color type: {other:?}")),
    };
    Ok(build_dibv5_from_rgba(info.width, info.height, &rgba))
}

fn build_dibv5_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let pixel_bytes = (width as usize) * (height as usize) * 4;
    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: width as i32,
        bV5Height: -(height as i32),
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: pixel_bytes as u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: 0x7352_4742,
        ..Default::default()
    };
    let mut out = Vec::with_capacity(size_of::<BITMAPV5HEADER>() + pixel_bytes);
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
        assert_eq!(u32::from_le_bytes(payload[0..4].try_into().unwrap()) as usize, hdr_len);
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
}
