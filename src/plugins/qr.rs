//! QR codes, drawn in memory. Nothing is sent anywhere.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use qrcodegen::{QrCode, QrCodeEcc};

use super::{Ask, Row, Run};
use crate::core::types::ExecOutcome;
use crate::platform::icons::RgbaIcon;
use crate::platform::paste::copy_image_to_clipboard;

/// The quiet zone the standard asks for, in modules.
const BORDER: i32 = 4;
const PREVIEW_PIXELS: i32 = 320;
const SAVED_PIXELS: i32 = 1024;

/// Reads `wifi <network> <password>`.
fn wifi_payload(text: &str) -> Option<String> {
    let rest = text
        .strip_prefix("wifi ")
        .or_else(|| text.strip_prefix("Wifi "))?
        .trim();
    let (network, password) = rest.rsplit_once(' ').unwrap_or((rest, ""));
    Some(wifi_code(network, password))
}

/// The text phones read as "join this network".
pub(super) fn wifi_code(network: &str, password: &str) -> String {
    let quote = |value: &str| {
        value.chars().fold(String::new(), |mut out, c| {
            if matches!(c, '\\' | ';' | ',' | ':' | '"') {
                out.push('\\');
            }
            out.push(c);
            out
        })
    };
    let kind = if password.is_empty() { "nopass" } else { "WPA" };
    format!("WIFI:T:{kind};S:{};P:{};;", quote(network), quote(password))
}

pub(super) fn draw_preview(text: &str) -> Option<RgbaIcon> {
    draw(text, PREVIEW_PIXELS)
}

fn draw(text: &str, target: i32) -> Option<RgbaIcon> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium)
        .or_else(|_| QrCode::encode_text(text, QrCodeEcc::Low))
        .ok()?;
    let modules = code.size() + BORDER * 2;
    let scale = (target / modules).max(2);
    let size = modules * scale;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dark = code.get_module(x / scale - BORDER, y / scale - BORDER);
            let shade = if dark { 0 } else { 255 };
            rgba.extend([shade, shade, shade, 255]);
        }
    }
    Some(RgbaIcon {
        width: size as u32,
        height: size as u32,
        rgba,
    })
}

pub(super) fn rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    let wifi = wifi_payload(&text);
    let title = match (&wifi, ask.uses_clipboard()) {
        (Some(_), _) => "QR Code to Join Wi-Fi",
        (None, true) => "QR Code of the Clipboard",
        (None, false) => "QR Code",
    };
    let payload = wifi.unwrap_or(text);
    let Some(image) = draw(&payload, PREVIEW_PIXELS) else {
        out.push(Row::hint(
            "Too long for a QR code",
            "The limit is about 2,900 characters",
            "qr ",
        ));
        return;
    };
    out.push(
        Row::call(
            title,
            super::row::one_line(&payload),
            "copy_qr",
            "Copy Image",
            &payload,
        )
        .image(image)
        .text(&payload)
        .action("save_qr", "Save to Downloads", "Ctrl+S")
        .action("copy", "Copy Text", "Ctrl+Shift+C"),
    );
    if ask.text.is_empty() {
        out.push(Row::hint(
            "Share a Wi-Fi network",
            "qr wifi NetworkName password",
            "qr wifi ",
        ));
    }
}

fn write_png(text: &str, path: PathBuf) -> Result<PathBuf> {
    let image = draw(text, SAVED_PIXELS).ok_or_else(|| anyhow!("Too long for a QR code"))?;
    let file =
        std::fs::File::create(&path).with_context(|| format!("create {}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&image.rgba)?;
    Ok(path)
}

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    let stamp = crate::core::now_epoch_secs();
    match run.action {
        "copy_qr" => {
            let path = write_png(run.payload, std::env::temp_dir().join("wincast-qr.png"))?;
            let copied = copy_image_to_clipboard(&path, true);
            // The picture can hold a Wi-Fi password, so it must not stay on disk.
            let _ = std::fs::remove_file(&path);
            copied?;
            Ok(ExecOutcome::Toast("Copied QR code".into()))
        }
        "save_qr" => {
            let folder = directories::UserDirs::new()
                .and_then(|dirs| dirs.download_dir().map(PathBuf::from))
                .ok_or_else(|| anyhow!("Downloads folder not found"))?;
            let path = write_png(run.payload, folder.join(format!("qr-{stamp}.png")))?;
            Ok(ExecOutcome::Toast(format!("Saved {}", path.display())))
        }
        other => Err(anyhow!("Unknown action {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_scannable_square_with_a_quiet_zone() {
        let image = draw("https://example.com", PREVIEW_PIXELS).unwrap();
        assert_eq!(image.width, image.height);
        assert_eq!(image.rgba.len(), (image.width * image.height * 4) as usize);
        assert!(image.width <= PREVIEW_PIXELS as u32);
        // The border is white; the first finder pattern starts right after it.
        let modules = 25 + BORDER as u32 * 2;
        let scale = image.width / modules;
        let at = |module: u32| {
            let offset = (module * scale * image.width + module * scale) as usize * 4;
            image.rgba[offset]
        };
        assert_eq!((at(0), at(3), at(4)), (255, 255, 0));
        assert!(draw(&"x".repeat(4_000), PREVIEW_PIXELS).is_none());
    }

    #[test]
    fn wifi_text_is_escaped() {
        assert_eq!(
            wifi_payload("wifi My Home pa;ss").as_deref(),
            Some("WIFI:T:WPA;S:My Home;P:pa\\;ss;;")
        );
        assert_eq!(
            wifi_payload("wifi Cafe").as_deref(),
            Some("WIFI:T:nopass;S:Cafe;P:;;")
        );
        assert_eq!(wifi_payload("hello"), None);
    }
}
