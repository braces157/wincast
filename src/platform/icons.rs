use std::io::BufWriter;
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use lru::LruCache;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BITMAPV5HEADER, DIB_RGB_COLORS,
    DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_INCACHEONLY,
};
use windows::core::PCWSTR;

const CACHE_CAPACITY: usize = 256;
const ICON_SIZE_PX: i32 = 128;

#[derive(Clone)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

struct IconRequest {
    key: String,
    on_ready: Box<dyn FnOnce(Option<RgbaIcon>) + Send>,
}

pub struct IconLoader {
    cache: Arc<Mutex<LruCache<String, RgbaIcon>>>,
    tx: mpsc::Sender<IconRequest>,
}

impl IconLoader {
    pub fn start(cache_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&cache_dir);
        let cache = Arc::new(Mutex::new(LruCache::new(
            NonZeroUsize::new(CACHE_CAPACITY).unwrap(),
        )));
        let (tx, rx) = mpsc::channel::<IconRequest>();
        let worker_cache = Arc::clone(&cache);

        let _ = std::thread::Builder::new()
            .name("wincast-icons".to_string())
            .spawn(move || icon_worker_loop(cache_dir, worker_cache, rx));

        Self { cache, tx }
    }

    pub fn get_cached(&self, key: &str) -> Option<RgbaIcon> {
        self.cache.lock().ok()?.get(key).cloned()
    }

    pub fn request(&self, key: String, on_ready: Box<dyn FnOnce(Option<RgbaIcon>) + Send>) {
        if let Some(hit) = self.get_cached(&key) {
            on_ready(Some(hit));
            return;
        }
        let _ = self.tx.send(IconRequest { key, on_ready });
    }
}

struct ComStaGuard(bool);

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct ScreenDcGuard(HDC);

impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

fn icon_worker_loop(
    cache_dir: PathBuf,
    cache: Arc<Mutex<LruCache<String, RgbaIcon>>>,
    rx: mpsc::Receiver<IconRequest>,
) {
    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let _com_guard = ComStaGuard(com_ok);

    while let Ok(req) = rx.recv() {
        if let Some(hit) = cache.lock().ok().and_then(|mut c| c.get(&req.key).cloned()) {
            (req.on_ready)(Some(hit));
            continue;
        }

        let disk_path = disk_cache_path(&cache_dir, &req.key);
        let icon = load_png_file(&disk_path).or_else(|| {
            let loaded = extract_shell_icon(&req.key)?;
            let _ = save_png_file(&disk_path, &loaded);
            Some(loaded)
        });

        if let Some(ref ic) = icon
            && let Ok(mut guard) = cache.lock()
        {
            guard.put(req.key, ic.clone());
        }
        (req.on_ready)(icon);
    }
}

fn disk_cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    let hash = blake3::hash(key.as_bytes()).to_hex();
    cache_dir.join(format!("v2_{hash}.png"))
}

/// Premultiplied-alpha area-average downsampler so high-DPI 128px shell icons
/// render razor-sharp without nearest-neighbor aliasing or bilinear shimmer.
pub fn downsample_rgba_box(icon: &RgbaIcon, max_dim: u32) -> RgbaIcon {
    if max_dim == 0 || (icon.width <= max_dim && icon.height <= max_dim) || icon.width == 0 || icon.height == 0 {
        return icon.clone();
    }
    let (ow, oh) = (icon.width as usize, icon.height as usize);
    let (tw, th) = if ow >= oh {
        (max_dim as usize, ((oh * max_dim as usize) / ow).max(1))
    } else {
        (((ow * max_dim as usize) / oh).max(1), max_dim as usize)
    };

    let mut out = vec![0u8; tw * th * 4];
    for dy in 0..th {
        let sy0 = dy * oh / th;
        let sy1 = ((dy + 1) * oh / th).max(sy0 + 1).min(oh);
        for dx in 0..tw {
            let sx0 = dx * ow / tw;
            let sx1 = ((dx + 1) * ow / tw).max(sx0 + 1).min(ow);
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut sum_a = 0u64;
            let mut count = 0u64;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let i = (sy * ow + sx) * 4;
                    let a = u64::from(icon.rgba[i + 3]);
                    sum_r += u64::from(icon.rgba[i]) * a;
                    sum_g += u64::from(icon.rgba[i + 1]) * a;
                    sum_b += u64::from(icon.rgba[i + 2]) * a;
                    sum_a += a;
                    count += 1;
                }
            }
            let di = (dy * tw + dx) * 4;
            let avg_a = (sum_a + count / 2) / count;
            if let Some(nz_a) = std::num::NonZeroU64::new(sum_a) {
                let half = nz_a.get() / 2;
                out[di] = ((sum_r + half) / nz_a).min(255) as u8;
                out[di + 1] = ((sum_g + half) / nz_a).min(255) as u8;
                out[di + 2] = ((sum_b + half) / nz_a).min(255) as u8;
                out[di + 3] = avg_a.min(255) as u8;
            }
        }
    }
    RgbaIcon {
        width: tw as u32,
        height: th as u32,
        rgba: out,
    }
}

fn extract_shell_icon(path: &str) -> Option<RgbaIcon> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.ok()?;
    let size = SIZE {
        cx: ICON_SIZE_PX,
        cy: ICON_SIZE_PX,
    };

    // Request high-DPI icon directly; INCACHEONLY first avoids OneDrive cloud downloads.
    let hbmp = unsafe {
        factory
            .GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_ICONONLY)
            .or_else(|_| factory.GetImage(size, SIIGBF_ICONONLY))
            .or_else(|_| factory.GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_BIGGERSIZEOK))
    }
    .ok()?;

    let _bmp_guard = BitmapGuard(hbmp);
    hbitmap_to_rgba(hbmp)
}

fn hbitmap_to_rgba(hbmp: HBITMAP) -> Option<RgbaIcon> {
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(hbmp.0),
            size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }

    let width = bm.bmWidth as u32;
    let height = bm.bmHeight as u32;
    let hdc = unsafe { GetDC(None) };
    if hdc.0.is_null() {
        return None;
    }
    let _dc_guard = ScreenDcGuard(hdc);

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bm.bmWidth,
            biHeight: -bm.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    let lines = unsafe {
        GetDIBits(
            hdc,
            hbmp,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return None;
    }

    bgra_to_rgba_in_place(&mut pixels);
    Some(RgbaIcon {
        width,
        height,
        rgba: pixels,
    })
}

fn bgra_to_rgba_in_place(pixels: &mut [u8]) {
    let mut any_alpha = false;
    let mut any_rgb = false;
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        any_alpha |= px[3] != 0;
        any_rgb |= (px[0] | px[1] | px[2]) != 0;
    }
    if !any_alpha && any_rgb {
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
}

fn save_png_file(path: &Path, icon: &RgbaIcon) -> Option<()> {
    let tmp = path.with_extension("png.tmp");
    let file = std::fs::File::create(&tmp).ok()?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, icon.width, icon.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header().ok()?;
    png_writer.write_image_data(&icon.rgba).ok()?;
    drop(png_writer);
    let _ = std::fs::rename(&tmp, path);
    Some(())
}

fn load_png_file(path: &Path) -> Option<RgbaIcon> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    buf.truncate(info.buffer_size());
    Some(RgbaIcon {
        width: info.width,
        height: info.height,
        rgba: buf,
    })
}

pub(crate) fn dibv5_to_png(dib: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if dib.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr_size = u32::from_le_bytes(dib[0..4].try_into().ok()?) as usize;
    let width = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height_raw = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let bpp = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let comp = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    if hdr_size < size_of::<BITMAPINFOHEADER>()
        || width <= 0
        || height_raw == 0
        || (bpp != 32 && bpp != 24)
    {
        return None;
    }
    let (w, h) = (width as usize, height_raw.unsigned_abs() as usize);
    let extra = if hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_BITFIELDS.0 {
        12
    } else {
        0
    };
    let offset = hdr_size + extra;
    let stride = (w * usize::from(bpp)).div_ceil(32) * 4;
    if dib.len() < offset + stride * h {
        return None;
    }
    let mut rgba = vec![0u8; w * h * 4];
    let step = if bpp == 32 { 4 } else { 3 };
    let has_alpha = bpp == 32 && hdr_size >= size_of::<BITMAPV5HEADER>();
    for row in 0..h {
        let src_row = if height_raw < 0 { row } else { h - 1 - row };
        let src = &dib[offset + src_row * stride..offset + (src_row + 1) * stride];
        let dst = &mut rgba[row * w * 4..(row + 1) * w * 4];
        for x in 0..w {
            dst[x * 4..x * 4 + 4].copy_from_slice(&[
                src[x * step + 2],
                src[x * step + 1],
                src[x * step],
                if has_alpha { src[x * 4 + 3] } else { 255 },
            ]);
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().ok()?.write_image_data(&rgba).ok()?;
    Some((out, w as u32, h as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_rgba_flips_channels_and_fixes_zero_alpha() {
        let mut px = vec![10, 20, 30, 128];
        bgra_to_rgba_in_place(&mut px);
        assert_eq!(px, vec![30, 20, 10, 128]);

        let mut legacy = vec![5, 15, 25, 0];
        bgra_to_rgba_in_place(&mut legacy);
        assert_eq!(legacy, vec![25, 15, 5, 255]);
    }

    #[test]
    fn png_disk_cache_round_trip() {
        let dir = std::env::temp_dir().join(format!("wincast-icon-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = disk_cache_path(&dir, "C:\\Windows\\notepad.exe");
        let icon = RgbaIcon {
            width: 2,
            height: 2,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128],
        };
        save_png_file(&path, &icon).unwrap();
        let loaded = load_png_file(&path).unwrap();
        assert_eq!((loaded.width, loaded.height), (2, 2));
        assert_eq!(loaded.rgba, icon.rgba);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dibv5_decodes_to_valid_png() {
        let header = BITMAPV5HEADER {
            bV5Size: size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: 1,
            bV5Height: -1,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_RGB,
            ..Default::default()
        };
        let mut dib = unsafe {
            std::slice::from_raw_parts(
                (&header as *const BITMAPV5HEADER).cast::<u8>(),
                size_of::<BITMAPV5HEADER>(),
            )
        }
        .to_vec();
        dib.extend_from_slice(&[30, 20, 10, 255]);
        let (png_bytes, w, h) = dibv5_to_png(&dib).unwrap();
        assert_eq!((w, h), (1, 1));
        assert!(png_bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn box_downsampler_averages_premultiplied_rgba_cleanly() {
        let src = RgbaIcon {
            width: 4,
            height: 4,
            rgba: [200, 100, 50, 255].repeat(16),
        };
        let dst = downsample_rgba_box(&src, 2);
        assert_eq!((dst.width, dst.height), (2, 2));
        assert_eq!(&dst.rgba[0..4], &[200, 100, 50, 255]);
    }
}
