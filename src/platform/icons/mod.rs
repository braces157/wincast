mod cache;
mod dib;
mod disk;
mod helper;
mod resample;
mod shell;
mod worker;

#[cfg(test)]
mod tests;

use std::sync::Arc;

pub(crate) use dib::dib_to_png;
pub(crate) use disk::prune_disk_cache;
pub(crate) use helper::{HELPER_FLAG, run_icon_helper};
pub use resample::resample_rgba_lanczos3;
pub use worker::IconLoader;

const PNG_THUMB_PREFIX: &str = "png_thumb:";

#[derive(Clone, PartialEq, Eq)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for RgbaIcon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RgbaIcon({}x{})", self.width, self.height)
    }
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
