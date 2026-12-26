//! Text in images, colors on the screen and reading aloud, using what Windows already has.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Ocr::OcrEngine;
use windows::Storage::{FileAccessMode, StorageFile};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{CLR_INVALID, GetDC, GetPixel, ReleaseDC};
use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SpVoice};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, IDC_CROSS, LWA_ALPHA, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetTimer, ShowWindow, WM_HOTKEY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{HSTRING, w};

use super::network::show_text;
use super::system::Com;
use super::{Ask, Row, Run, lock};
use crate::core::types::{ExecOutcome, PreviewMetaRow};

// ---- Text from an image ----

/// The newest copied image, from clipboard history.
fn latest_image(ask: &Ask) -> Option<String> {
    let clips = lock(ask.storage).list_clipboard_summaries(100).ok()?;
    clips
        .into_iter()
        .filter(|clip| clip.image_path.is_some())
        .max_by_key(|clip| clip.last_copied_at)
        .and_then(|clip| clip.image_path)
        .filter(|path| Path::new(path).is_file())
}

fn is_image_file(path: &str) -> bool {
    let kind = path
        .rsplit_once('.')
        .map_or("", |(_, kind)| kind)
        .to_ascii_lowercase();
    ["png", "jpg", "jpeg", "bmp", "gif", "tif", "tiff", "webp"].contains(&kind.as_str())
        && path.get(1..3) == Some(":\\")
        && Path::new(path).is_file()
}

pub(super) fn ocr_rows(ask: &Ask, out: &mut Vec<Row>) {
    let row = |title: &str, note: String, path: &str| {
        Row::call(title, note, "ocr", "Copy Text", path).action(
            "ocr_show",
            "Show Text",
            "Ctrl+Enter",
        )
    };
    if !ask.text.is_empty() {
        let path = ask.text.trim_matches('"');
        if is_image_file(path) {
            out.push(row("Read Text in Image", path.to_owned(), path));
        }
        return;
    }
    if let Some(path) = latest_image(ask) {
        out.push(row(
            "Read Text in the Last Copied Image",
            "Recognized on this PC by Windows".into(),
            &path,
        ));
    } else {
        out.push(Row::hint(
            "Copy an image first",
            "Take a screenshot with Win+Shift+S, then run this again",
            "ocr",
        ));
    }
    out.push(Row::open(
        "Take a Screenshot",
        "Then type ocr again",
        "ms-screenclip:",
    ));
}

fn read_text(path: &str) -> Result<String> {
    // WinRT needs COM on this thread. The guard also outlives every object below.
    let _com = Com::enter();
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?
        .join()
        .context("open the image")?;
    let stream = file.OpenAsync(FileAccessMode::Read)?.join()?;
    let bitmap = BitmapDecoder::CreateAsync(&stream)?
        .join()?
        .GetSoftwareBitmapAsync()?
        .join()?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|_| anyhow!("Windows has no text recognition for your languages"))?;
    let limit = OcrEngine::MaxImageDimension()? as i32;
    if bitmap.PixelWidth()?.max(bitmap.PixelHeight()?) > limit {
        return Err(anyhow!("The image is larger than {limit} pixels"));
    }
    let lines: Vec<String> = engine
        .RecognizeAsync(&bitmap)?
        .join()?
        .Lines()?
        .into_iter()
        .filter_map(|line| line.Text().ok())
        .map(|line| line.to_string_lossy())
        .collect();
    if lines.is_empty() {
        return Err(anyhow!("No text found in the image"));
    }
    Ok(lines.join("\n"))
}

pub(super) fn run_ocr(run: &Run) -> Result<ExecOutcome> {
    let text = read_text(run.payload)?;
    let words = text.split_whitespace().count();
    match run.action {
        "ocr" => Ok(ExecOutcome::CopyAndToast {
            toast: format!("Copied {words} words"),
            text,
        }),
        "ocr_show" => Ok(show_text(
            "Text in Image",
            text,
            vec![PreviewMetaRow::new("Words", words.to_string())],
        )),
        other => Err(anyhow!("Unknown action {other}")),
    }
}

// ---- Screen color picker ----

const PICKER_CLASS: windows::core::PCWSTR = w!("WincastColorPicker");
const PICKER_TIMEOUT_MS: u32 = 60_000;
const CANCELED: usize = 0;
const PICKED: usize = 1;

unsafe extern "system" fn picker_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // Acting on release would let the press through to the window below.
        WM_LBUTTONDOWN => LRESULT(0),
        WM_LBUTTONUP => {
            // SAFETY: Ends the loop on the thread that owns this window.
            unsafe { PostQuitMessage(PICKED as i32) };
            LRESULT(0)
        }
        WM_RBUTTONUP | WM_HOTKEY | WM_TIMER => {
            // SAFETY: As above.
            unsafe { PostQuitMessage(CANCELED as i32) };
            LRESULT(0)
        }
        // SAFETY: Forwards exactly what Windows passed in.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Covers the screen with an almost invisible window until the user clicks, then reads the
/// pixel under the pointer. `None` when canceled with Escape, a right click or after a minute.
fn pick_color() -> Option<(u8, u8, u8)> {
    // SAFETY: The window lives and dies on this thread, and the class procedure is static.
    unsafe {
        let module = GetModuleHandleW(None).ok().map(HINSTANCE::from)?;
        // Registering again after the first use fails harmlessly.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(picker_proc),
            hInstance: module,
            hCursor: LoadCursorW(None, IDC_CROSS).ok()?,
            lpszClassName: PICKER_CLASS,
            ..Default::default()
        });
        let window = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PICKER_CLASS,
            w!("Wincast color picker"),
            WS_POPUP,
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            None,
            None,
            Some(module),
            None,
        )
        .ok()?;
        // Fully transparent windows do not receive clicks, so one step of opacity is kept.
        let _ = SetLayeredWindowAttributes(window, COLORREF(0), 1, LWA_ALPHA);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        let _ = RegisterHotKey(Some(window), 1, HOT_KEY_MODIFIERS(0), VK_ESCAPE.0.into());
        SetTimer(Some(window), 1, PICKER_TIMEOUT_MS, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
        let mut pointer = POINT::default();
        let picked = message.wParam.0 == PICKED && GetCursorPos(&mut pointer).is_ok();
        let _ = UnregisterHotKey(Some(window), 1);
        let _ = ShowWindow(window, SW_HIDE);
        let _ = DestroyWindow(window);
        if !picked {
            return None;
        }
        // Two frames, so the overlay is gone from the picture that is read.
        let _ = DwmFlush();
        let _ = DwmFlush();
        let screen = GetDC(None);
        let color = GetPixel(screen, pointer.x, pointer.y);
        ReleaseDC(None, screen);
        (color.0 != CLR_INVALID).then_some((
            color.0 as u8,
            (color.0 >> 8) as u8,
            (color.0 >> 16) as u8,
        ))
    }
}

fn picker_row() -> Row {
    Row::call(
        "Pick a Color from the Screen",
        "Click anywhere to copy its hex code. Escape cancels",
        "pick",
        "Pick Color",
        "",
    )
}

const PICKER_WORDS: &str = "eyedropper dropper colour hex pixel";

pub(super) fn picker_entry(key: &str) -> Option<Row> {
    (key == "pick").then(|| picker_row().entry("pick", PICKER_WORDS))
}

pub(super) fn picker_rows(_: &Ask, out: &mut Vec<Row>) {
    out.push(picker_row());
}

pub(super) fn picker_root(ask: &Ask, out: &mut Vec<Row>) {
    if super::provider::words_match(ask.text, "Pick a Color from the Screen", PICKER_WORDS) {
        out.extend(picker_entry("pick"));
    }
}

pub(super) fn run_picker(run: &Run) -> Result<ExecOutcome> {
    if run.action != "pick" {
        return Err(anyhow!("Unknown action {}", run.action));
    }
    std::thread::Builder::new()
        .name("wincast-color-picker".into())
        .stack_size(256 * 1024)
        .spawn(|| {
            // The launcher closes first, so its own window is not what gets picked.
            std::thread::sleep(Duration::from_millis(200));
            if let Some((r, g, b)) = pick_color() {
                let hex = format!("#{r:02X}{g:02X}{b:02X}");
                if crate::platform::paste::copy_text_to_clipboard(&hex, true).is_ok() {
                    crate::platform::notice::show(
                        &format!("Copied {hex}"),
                        &format!("rgb({r}, {g}, {b})"),
                    );
                }
            }
        })?;
    Ok(ExecOutcome::Hide)
}

// ---- Read aloud ----

/// Counts requests. A voice stops as soon as the count moves past its own number.
static SPEECH: AtomicU64 = AtomicU64::new(0);
static SPEAKING: AtomicU64 = AtomicU64::new(0);

pub(super) fn say_rows(ask: &Ask, out: &mut Vec<Row>) {
    if SPEAKING.load(Ordering::Acquire) != 0 {
        out.push(Row::call(
            "Stop Reading",
            "Ends the voice now",
            "hush",
            "Stop",
            "",
        ));
    }
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let note = if ask.uses_clipboard() {
        "Reads the clipboard"
    } else {
        "Reads what you typed"
    };
    let title = format!("Read Aloud “{}”", super::row::one_line(&text));
    out.push(Row::call(title, note, "say", "Read Aloud", text));
}

fn speak(text: &str, number: u64) -> Result<()> {
    const CHECK_MS: u32 = 200;
    let _com = Com::enter();
    // SAFETY: COM is initialized for this scope, and the voice copies the text it is given.
    unsafe {
        let voice: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_ALL)?;
        // SPF_IS_NOT_XML: typed text such as `a < b` must not be read as markup.
        voice.Speak(
            &HSTRING::from(text),
            (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32,
            None,
        )?;
        // The voice owns this event. Wake periodically to check for a stop or replacement.
        let done = voice.SpeakCompleteEvent();
        while SPEECH.load(Ordering::Acquire) == number {
            match WaitForSingleObject(done, CHECK_MS) {
                WAIT_OBJECT_0 => break,
                WAIT_TIMEOUT => continue,
                _ => return Err(std::io::Error::last_os_error().into()),
            }
        }
    }
    Ok(())
}

pub(super) fn run_say(run: &Run) -> Result<ExecOutcome> {
    let number = SPEECH.fetch_add(1, Ordering::AcqRel) + 1;
    match run.action {
        "hush" => Ok(ExecOutcome::Toast("Stopped reading".into())),
        "say" => {
            let text = run.payload.to_owned();
            std::thread::Builder::new()
                .name("wincast-speech".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    SPEAKING.fetch_add(1, Ordering::AcqRel);
                    let _ = speak(&text, number);
                    SPEAKING.fetch_sub(1, Ordering::AcqRel);
                })?;
            Ok(ExecOutcome::Toast("Reading aloud".into()))
        }
        other => Err(anyhow!("Unknown action {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_image_files_are_read() {
        assert!(!is_image_file(r"\\server\share\a.png"));
        assert!(!is_image_file("a.png"));
        assert!(!is_image_file(r"C:\Windows\explorer.exe"));
        let bitmap = r"C:\Windows\Web\Wallpaper\Windows\img0.jpg";
        assert_eq!(is_image_file(bitmap), Path::new(bitmap).is_file());
    }

    /// Draws black text on white with GDI and saves it as a PNG.
    fn picture_of(text: &str) -> std::path::PathBuf {
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            CreateFontW, DIB_RGB_COLORS, DeleteDC, DeleteObject, FONT_CHARSET, FONT_CLIP_PRECISION,
            FONT_OUTPUT_PRECISION, FONT_QUALITY, GdiFlush, PatBlt, SelectObject, TextOutW,
            WHITENESS,
        };
        const WIDTH: i32 = 640;
        const HEIGHT: i32 = 120;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut rgba = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
        // SAFETY: Every GDI object is created, used and deleted here, and the pixel slice
        // covers exactly the section Windows allocated.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: WIDTH,
                    biHeight: -HEIGHT,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let font = CreateFontW(
                56,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                FONT_CHARSET(1),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(4),
                0,
                w!("Segoe UI"),
            );
            let old_bitmap = SelectObject(dc, bitmap.into());
            let old_font = SelectObject(dc, font.into());
            let _ = PatBlt(dc, 0, 0, WIDTH, HEIGHT, WHITENESS);
            let _ = TextOutW(dc, 24, 24, &wide);
            let _ = GdiFlush();
            let pixels =
                std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), (WIDTH * HEIGHT) as usize);
            pixels
                .iter()
                .for_each(|[b, g, r, _]| rgba.extend([*r, *g, *b, 255]));
            SelectObject(dc, old_font);
            SelectObject(dc, old_bitmap);
            let _ = DeleteObject(font.into());
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
        }
        let path = std::env::temp_dir().join(format!("wincast-ocr-{}.png", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let mut encoder = png::Encoder::new(file, WIDTH as u32, HEIGHT as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&rgba)
            .unwrap();
        path
    }

    #[test]
    fn windows_reads_text_from_a_picture() {
        let path = picture_of("Hello Wincast 2027");
        // Every use runs on a thread of its own, with COM starting and ending there.
        for _ in 0..3 {
            let file = path.to_string_lossy().into_owned();
            match std::thread::spawn(move || read_text(&file)).join().unwrap() {
                Ok(text) => assert!(text.contains("Hello") && text.contains("2027"), "{text}"),
                // Build servers can lack the language files.
                Err(err) => assert!(err.to_string().contains("no text recognition"), "{err}"),
            }
        }
        std::fs::remove_file(&path).unwrap();
    }
}
