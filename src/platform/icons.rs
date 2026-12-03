use std::io::BufWriter;
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
const PREVIEW_CACHE_CAPACITY: usize = 16;
const ICON_SIZE_PX: i32 = 256;
const PNG_THUMB_MAX_PX: u32 = 128;
const PNG_THUMB_PREFIX: &str = "png_thumb:";

#[derive(Clone)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone)]
pub struct PreviewBitmap {
    pub icon: RgbaIcon,
    pub meta_text: String,
}

struct IconRequest {
    key: String,
    on_ready: Box<dyn FnOnce(Option<RgbaIcon>) + Send>,
}

struct PreviewRequest {
    generation: u64,
    path: PathBuf,
    max_dim: u32,
    on_ready: Box<dyn FnOnce(u64, Option<PreviewBitmap>) + Send>,
}

pub struct IconLoader {
    cache: Arc<Mutex<LruCache<String, RgbaIcon>>>,
    tx: mpsc::Sender<IconRequest>,
    preview_cache: Arc<Mutex<LruCache<String, PreviewBitmap>>>,
    preview_gen: Arc<AtomicU64>,
    preview_tx: mpsc::Sender<PreviewRequest>,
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

        let preview_cache = Arc::new(Mutex::new(LruCache::new(
            NonZeroUsize::new(PREVIEW_CACHE_CAPACITY).unwrap(),
        )));
        let preview_gen = Arc::new(AtomicU64::new(0));
        let (preview_tx, preview_rx) = mpsc::channel::<PreviewRequest>();
        let p_cache = Arc::clone(&preview_cache);
        let p_gen = Arc::clone(&preview_gen);

        let _ = std::thread::Builder::new()
            .name("wincast-previews".to_string())
            .spawn(move || preview_worker_loop(p_cache, p_gen, preview_rx));

        Self {
            cache,
            tx,
            preview_cache,
            preview_gen,
            preview_tx,
        }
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

    pub fn get_cached_png_thumb(&self, path: &Path) -> Option<RgbaIcon> {
        let key = format!("{PNG_THUMB_PREFIX}{}", path.display());
        self.get_cached(&key)
    }

    pub fn request_png_thumb(
        &self,
        path: PathBuf,
        on_ready: Box<dyn FnOnce(Option<RgbaIcon>) + Send>,
    ) {
        let key = format!("{PNG_THUMB_PREFIX}{}", path.display());
        self.request(key, on_ready);
    }

    pub fn next_preview_gen(&self) -> u64 {
        self.preview_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn is_preview_gen_current(&self, generation: u64) -> bool {
        self.preview_gen.load(Ordering::SeqCst) == generation
    }

    pub fn get_cached_png_preview(&self, path: &Path, max_dim: u32) -> Option<PreviewBitmap> {
        let key = format!("{}@{max_dim}", path.display());
        self.preview_cache.lock().ok()?.get(&key).cloned()
    }

    pub fn request_png_preview(
        &self,
        generation: u64,
        path: PathBuf,
        max_dim: u32,
        on_ready: Box<dyn FnOnce(u64, Option<PreviewBitmap>) + Send>,
    ) {
        if let Some(hit) = self.get_cached_png_preview(&path, max_dim) {
            on_ready(generation, Some(hit));
            return;
        }
        let _ = self.preview_tx.send(PreviewRequest {
            generation,
            path,
            max_dim,
            on_ready,
        });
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
            let loaded = if let Some(png_path) = req.key.strip_prefix(PNG_THUMB_PREFIX) {
                let (w, h, rgba, _, _) =
                    crate::core::load_png_rgba_scaled(Path::new(png_path), PNG_THUMB_MAX_PX)?;
                RgbaIcon { width: w, height: h, rgba }
            } else {
                extract_shell_icon(&req.key)?
            };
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

fn preview_worker_loop(
    cache: Arc<Mutex<LruCache<String, PreviewBitmap>>>,
    latest_gen: Arc<AtomicU64>,
    rx: mpsc::Receiver<PreviewRequest>,
) {
    while let Ok(req) = rx.recv() {
        if req.generation != latest_gen.load(Ordering::SeqCst) {
            continue;
        }
        let cache_key = format!("{}@{}", req.path.display(), req.max_dim);
        if let Some(hit) = cache.lock().ok().and_then(|mut c| c.get(&cache_key).cloned()) {
            if req.generation == latest_gen.load(Ordering::SeqCst) {
                (req.on_ready)(req.generation, Some(hit));
            }
            continue;
        }
        let loaded = crate::core::load_png_rgba_scaled(&req.path, req.max_dim).map(|(w, h, rgba, ow, oh)| {
            PreviewBitmap {
                icon: RgbaIcon { width: w, height: h, rgba },
                meta_text: crate::core::format_image_meta(&req.path, ow, oh),
            }
        });
        if let Some(ref bmp) = loaded
            && let Ok(mut guard) = cache.lock()
        {
            guard.put(cache_key, bmp.clone());
        }
        if req.generation == latest_gen.load(Ordering::SeqCst) {
            (req.on_ready)(req.generation, loaded);
        }
    }
}

fn disk_cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    let hash = blake3::hash(key.as_bytes()).to_hex();
    cache_dir.join(format!("v3_{hash}.png"))
}

fn lanczos3_weight(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        1.0
    } else if ax >= 3.0 {
        0.0
    } else {
        let pix = std::f32::consts::PI * ax;
        let pix3 = pix / 3.0;
        (pix.sin() / pix) * (pix3.sin() / pix3)
    }
}

fn build_lanczos3_taps(src_len: usize, dst_len: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = src_len as f32 / dst_len as f32;
    let filter_scale = ratio.max(1.0);
    let support = 3.0 * filter_scale;
    let max_idx = (src_len - 1) as f32;
    let mut taps = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * ratio - 0.5;
        let left = (center - support).floor().max(0.0) as usize;
        let right = (center + support).ceil().min(max_idx) as usize;
        let mut weights = Vec::with_capacity(right - left + 1);
        let mut sum = 0.0f32;
        for s in left..=right {
            let w = lanczos3_weight((s as f32 - center) / filter_scale);
            weights.push(w);
            sum += w;
        }
        if sum.abs() > 1e-6 {
            let inv = 1.0 / sum;
            for w in &mut weights {
                *w *= inv;
            }
        }
        taps.push((left, weights));
    }
    taps
}

fn predecimate_rgba_box(icon: &RgbaIcon, tw: usize, th: usize) -> RgbaIcon {
    let (ow, oh) = (icon.width as usize, icon.height as usize);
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
                let row = sy * ow;
                for sx in sx0..sx1 {
                    let i = (row + sx) * 4;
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

/// Separable two-pass premultiplied-alpha Lanczos-3 resampler so icons match
/// Slint's physical target pixels 1:1 without nearest-neighbor aliasing or dark fringes.
/// Large multi-megapixel images (>256x256, >2x shrink) pre-decimate in O(W*H) to 2x target
/// before applying Lanczos-3 so 4K clipboard screenshots scale in a few milliseconds.
pub fn resample_rgba_lanczos3(icon: &RgbaIcon, max_dim: u32, allow_upscale: bool) -> RgbaIcon {
    if max_dim == 0 || icon.width == 0 || icon.height == 0 {
        return icon.clone();
    }
    let long_edge = icon.width.max(icon.height);
    if long_edge == max_dim || (!allow_upscale && long_edge < max_dim) {
        return icon.clone();
    }
    let (ow, oh) = (icon.width as usize, icon.height as usize);
    let (tw, th) = if ow >= oh {
        (
            max_dim as usize,
            ((oh as f64 * f64::from(max_dim) / ow as f64).round() as usize).max(1),
        )
    } else {
        (
            ((ow as f64 * f64::from(max_dim) / oh as f64).round() as usize).max(1),
            max_dim as usize,
        )
    };

    let predecimated;
    let src = if ow * oh > 256 * 256 && (ow > tw * 2 || oh > th * 2) {
        predecimated = predecimate_rgba_box(icon, (tw * 2).min(ow), (th * 2).min(oh));
        &predecimated
    } else {
        icon
    };
    let (sw, sh) = (src.width as usize, src.height as usize);

    let x_taps = build_lanczos3_taps(sw, tw);
    let y_taps = build_lanczos3_taps(sh, th);

    let mut horiz = vec![[0.0f32; 4]; sh * tw];
    for sy in 0..sh {
        let src_row = sy * sw;
        let dst_row = sy * tw;
        for (dx, (left, weights)) in x_taps.iter().enumerate() {
            let mut acc = [0.0f32; 4];
            for (k, &w) in weights.iter().enumerate() {
                let si = (src_row + left + k) * 4;
                let a = f32::from(src.rgba[si + 3]) * (1.0 / 255.0);
                let aw = a * w;
                acc[0] += f32::from(src.rgba[si]) * (1.0 / 255.0) * aw;
                acc[1] += f32::from(src.rgba[si + 1]) * (1.0 / 255.0) * aw;
                acc[2] += f32::from(src.rgba[si + 2]) * (1.0 / 255.0) * aw;
                acc[3] += aw;
            }
            horiz[dst_row + dx] = acc;
        }
    }

    let mut out = vec![0u8; tw * th * 4];
    for (dy, (top, weights)) in y_taps.iter().enumerate() {
        let dst_row = dy * tw;
        for dx in 0..tw {
            let mut acc = [0.0f32; 4];
            for (k, &w) in weights.iter().enumerate() {
                let px = horiz[(top + k) * tw + dx];
                acc[0] += px[0] * w;
                acc[1] += px[1] * w;
                acc[2] += px[2] * w;
                acc[3] += px[3] * w;
            }
            let a = acc[3].clamp(0.0, 1.0);
            let di = (dst_row + dx) * 4;
            if a > 1e-5 {
                let inv_a = 1.0 / a;
                out[di] = ((acc[0] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[di + 1] = ((acc[1] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[di + 2] = ((acc[2] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[di + 3] = (a * 255.0).round() as u8;
            }
        }
    }

    RgbaIcon {
        width: tw as u32,
        height: th as u32,
        rgba: out,
    }
}

fn is_local_app_icon_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with("shell:appsfolder\\")
        || lower.ends_with(".lnk")
        || lower.ends_with(".exe")
        || lower.ends_with(".ico")
        || lower.ends_with(".msc")
        || lower.ends_with(".cpl")
}

fn extract_shell_icon(path: &str) -> Option<RgbaIcon> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.ok()?;
    let size = SIZE {
        cx: ICON_SIZE_PX,
        cy: ICON_SIZE_PX,
    };

    // For local app shortcuts/executables, prefer direct 256px icon decode over stale cache;
    // for general files, keep INCACHEONLY first so OneDrive cloud files are never hydrated.
    let hbmp = unsafe {
        if is_local_app_icon_path(path) {
            factory
                .GetImage(size, SIIGBF_ICONONLY)
                .or_else(|_| factory.GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_ICONONLY))
                .or_else(|_| factory.GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_BIGGERSIZEOK))
        } else {
            factory
                .GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_ICONONLY)
                .or_else(|_| factory.GetImage(size, SIIGBF_ICONONLY))
                .or_else(|_| factory.GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_BIGGERSIZEOK))
        }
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
    dib_to_png(dib)
}

pub(crate) fn dib_to_png(dib: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if dib.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr_size = u32::from_le_bytes(dib[0..4].try_into().ok()?) as usize;
    let width = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height_raw = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let bpp = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let comp = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().ok()?) as usize;
    if hdr_size < size_of::<BITMAPINFOHEADER>()
        || width <= 0
        || height_raw == 0
        || (bpp != 32 && bpp != 24)
        || (comp != BI_RGB.0 && comp != BI_BITFIELDS.0)
    {
        return None;
    }
    let (w, h) = (width as usize, height_raw.unsigned_abs() as usize);
    let extra = if hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_BITFIELDS.0 {
        12
    } else if hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_RGB.0 {
        clr_used.checked_mul(4)?
    } else {
        0
    };
    let offset = hdr_size.checked_add(extra)?;
    let stride = w.checked_mul(usize::from(bpp))?.div_ceil(32).checked_mul(4)?;
    let pixel_bytes = stride.checked_mul(h)?;
    if dib.len() < offset.checked_add(pixel_bytes)? {
        return None;
    }
    let mut rgba = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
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
    fn cf_dib_24bit_and_32bit_decode_to_valid_png() {
        // 24-bit bottom-up 2x1 BITMAPINFOHEADER (stride padded to 8 bytes: 6 pixel bytes + 2 pad).
        let header24 = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 2,
            biHeight: 1,
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut dib24 = unsafe {
            std::slice::from_raw_parts(
                (&header24 as *const BITMAPINFOHEADER).cast::<u8>(),
                size_of::<BITMAPINFOHEADER>(),
            )
        }
        .to_vec();
        // BGR pixels: (10, 20, 30) and (40, 50, 60) + 2 padding bytes.
        dib24.extend_from_slice(&[10, 20, 30, 40, 50, 60, 0, 0]);
        let (png24, w24, h24) = dib_to_png(&dib24).unwrap();
        assert_eq!((w24, h24), (2, 1));
        assert!(png24.starts_with(b"\x89PNG"));
        let mut reader = png::Decoder::new(&png24[..]).read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..info.buffer_size()], &[30, 20, 10, 255, 60, 50, 40, 255]);

        // 32-bit top-down 1x1 BITMAPINFOHEADER (alpha byte ignored -> forced opaque 255).
        let header32 = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: -1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut dib32 = unsafe {
            std::slice::from_raw_parts(
                (&header32 as *const BITMAPINFOHEADER).cast::<u8>(),
                size_of::<BITMAPINFOHEADER>(),
            )
        }
        .to_vec();
        dib32.extend_from_slice(&[5, 15, 25, 0]);
        let (png32, w32, h32) = dib_to_png(&dib32).unwrap();
        assert_eq!((w32, h32), (1, 1));
        let mut reader = png::Decoder::new(&png32[..]).read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..info.buffer_size()], &[25, 15, 5, 255]);
    }

    #[test]
    fn lanczos3_resampler_preserves_uniform_color_and_avoids_dark_halo() {
        let uniform = RgbaIcon {
            width: 16,
            height: 16,
            rgba: [200, 100, 50, 255].repeat(256),
        };
        let dst = resample_rgba_lanczos3(&uniform, 7, false);
        assert_eq!((dst.width, dst.height), (7, 7));
        assert_eq!(&dst.rgba[0..4], &[200, 100, 50, 255]);

        // White rounded badge on fully transparent background downscaled to 175% DPI size (256 -> 84).
        let mut badge = vec![0u8; 256 * 256 * 4];
        for y in 0..256 {
            for x in 0..256 {
                let dx = x as f32 - 127.5;
                let dy = y as f32 - 127.5;
                if dx * dx + dy * dy <= 100.0 * 100.0 {
                    let i = (y * 256 + x) * 4;
                    badge[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        let icon = RgbaIcon {
            width: 256,
            height: 256,
            rgba: badge,
        };
        let scaled = resample_rgba_lanczos3(&icon, 84, true);
        assert_eq!((scaled.width, scaled.height), (84, 84));
        let mut semi_count = 0usize;
        for px in scaled.rgba.as_chunks::<4>().0 {
            if px[3] > 20 && px[3] < 235 {
                semi_count += 1;
                // Premultiplied Lanczos must keep white straight RGB on semi-transparent edges (no dark halo).
                assert!(px[0] >= 250 && px[1] >= 250 && px[2] >= 250, "dark halo on edge: {px:?}");
            }
        }
        assert!(semi_count >= 40, "expected smooth anti-aliased edge pixels, got {semi_count}");
    }

    #[test]
    fn lanczos3_resampler_handles_exact_and_upscale_flags() {
        let small = RgbaIcon {
            width: 32,
            height: 32,
            rgba: [64, 160, 240, 255].repeat(32 * 32),
        };
        let no_up = resample_rgba_lanczos3(&small, 84, false);
        assert_eq!((no_up.width, no_up.height), (32, 32));
        let up = resample_rgba_lanczos3(&small, 84, true);
        assert_eq!((up.width, up.height), (84, 84));
        assert_eq!(&up.rgba[(42 * 84 + 42) * 4..(42 * 84 + 42) * 4 + 4], &[64, 160, 240, 255]);
    }

    #[test]
    fn large_screenshot_predecimation_and_async_png_loader_work_cleanly() {
        // 2868x1844 (5.3M px) high-DPI screenshot downscales cleanly via fast pre-decimation + Lanczos-3.
        let large = RgbaIcon {
            width: 2868,
            height: 1844,
            rgba: [42, 128, 220, 255].repeat(2868 * 1844),
        };
        let thumb = resample_rgba_lanczos3(&large, 128, false);
        assert_eq!((thumb.width, thumb.height), (128, 82));
        assert_eq!(&thumb.rgba[(40 * 128 + 64) * 4..(40 * 128 + 64) * 4 + 4], &[42, 128, 220, 255]);

        let dir = std::env::temp_dir().join(format!("wincast-png-async-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src_png = dir.join("clip_sample.png");
        let sample = RgbaIcon {
            width: 320,
            height: 180,
            rgba: [90, 180, 250, 255].repeat(320 * 180),
        };
        save_png_file(&src_png, &sample).unwrap();

        let loader = IconLoader::start(dir.join("cache"));
        assert!(loader.get_cached_png_thumb(&src_png).is_none());
        let (tx, rx) = mpsc::channel();
        loader.request_png_thumb(
            src_png.clone(),
            Box::new(move |ic| {
                let _ = tx.send(ic);
            }),
        );
        let got_thumb = rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap().unwrap();
        assert_eq!((got_thumb.width, got_thumb.height), (128, 72));
        assert!(loader.get_cached_png_thumb(&src_png).is_some());

        let gen1 = loader.next_preview_gen();
        assert!(loader.is_preview_gen_current(gen1));
        let (ptx, prx) = mpsc::channel();
        loader.request_png_preview(
            gen1,
            src_png.clone(),
            200,
            Box::new(move |g, bmp| {
                let _ = ptx.send((g, bmp));
            }),
        );
        let (done_g, bmp) = prx.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        assert_eq!(done_g, gen1);
        let bmp = bmp.unwrap();
        assert_eq!((bmp.icon.width, bmp.icon.height), (200, 113));
        assert!(bmp.meta_text.contains("320 × 180"));
        assert!(loader.get_cached_png_preview(&src_png, 200).is_some());

        let gen2 = loader.next_preview_gen();
        assert!(!loader.is_preview_gen_current(gen1));
        assert!(loader.is_preview_gen_current(gen2));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
