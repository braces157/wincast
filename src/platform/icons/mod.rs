mod cache;
mod dib;
mod disk;
mod resample;
mod shell;
mod worker;

#[cfg(test)]
mod tests;

use std::sync::Arc;

pub(crate) use dib::{dib_to_png, dib_to_png as dibv5_to_png};
pub(crate) use disk::prune_disk_cache;
pub use resample::resample_rgba_lanczos3;
pub use worker::IconLoader;

const PNG_THUMB_PREFIX: &str = "png_thumb:";

#[derive(Clone)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone)]
pub struct PreviewBitmap {
    pub icon: Arc<RgbaIcon>,
    pub meta_text: String,
}

fn write_rgba_png(writer: impl std::io::Write, width: u32, height: u32, rgba: &[u8]) -> Option<()> {
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()
}
