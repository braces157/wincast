use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufWriter, Write};
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use lru::LruCache;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject,
    GetDC, GetDIBits, GetObjectW, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_INCACHEONLY,
};
use windows::core::PCWSTR;

const CACHE_CAPACITY: usize = 256;
const PREVIEW_CACHE_CAPACITY: usize = 16;
const ICON_CACHE_BYTE_BUDGET: usize = 8 * 1024 * 1024;
const PREVIEW_CACHE_BYTE_BUDGET: usize = 16 * 1024 * 1024;
const ICON_SIZE_PX: i32 = 256;
const SHELL_ICON_DOWNSCALE_THRESHOLD_PX: u32 = 96;
const SHELL_ICON_CACHED_MAX_PX: u32 = 64;
const PNG_THUMB_MAX_PX: u32 = 128;
const PNG_THUMB_PREFIX: &str = "png_thumb:";
const ICON_PENDING_CAP: usize = 128;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);
const NEGATIVE_CACHE_MAX: usize = 512;
const DISK_CACHE_MAX_FILES: usize = 256;
const DISK_CACHE_MAX_BYTES: u64 = 8 * 1024 * 1024;
const STALE_TMP_MAX_AGE: Duration = Duration::from_secs(300);
const MAX_CACHED_PNG_DIM: u32 = 16_384;
const MAX_CACHED_PNG_RGBA_BYTES: usize = 64 * 1024 * 1024;
const MAX_DIB_DIM: usize = 16_384;
const MAX_DIB_RGBA_BYTES: usize = 128 * 1024 * 1024;
const EXCLUDED_EXTENSION_CACHE: &[&str] = &[
    ".exe",
    ".lnk",
    ".ico",
    ".url",
    ".appref-ms",
    ".msc",
    ".cpl",
    ".png",
    ".jpg",
    ".jpeg",
    ".webp",
    ".bmp",
    ".gif",
];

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

struct IconRequest {
    key: String,
    cache_key: String,
    on_ready: Box<dyn FnOnce(Option<RgbaIcon>) + Send>,
}

struct PreviewRequest {
    generation: u64,
    path: PathBuf,
    max_dim: u32,
    on_ready: Box<dyn FnOnce(u64, Option<PreviewBitmap>) + Send>,
}

type IconCallback = Box<dyn FnOnce(Option<RgbaIcon>) + Send>;

#[derive(Default)]
struct IconQueueState {
    pending: VecDeque<IconRequest>,
    in_flight: HashSet<String>,
    followers: HashMap<String, Vec<IconCallback>>,
}

impl IconQueueState {
    // Only a new job needs to wake the worker.
    fn enqueue(&mut self, key: String, cache_key: String, on_ready: IconCallback) -> bool {
        if self.in_flight.contains(&cache_key) {
            self.followers.entry(cache_key).or_default().push(on_ready);
            return false;
        }
        if self.pending.len() == ICON_PENDING_CAP
            && let Some(dropped) = self.pending.pop_front()
        {
            self.in_flight.remove(&dropped.cache_key);
            self.followers.remove(&dropped.cache_key);
        }
        self.in_flight.insert(cache_key.clone());
        self.pending.push_back(IconRequest {
            key,
            cache_key,
            on_ready,
        });
        true
    }
}

struct ByteBudgetedLru<V> {
    entries: LruCache<String, V>,
    bytes: usize,
    max_bytes: usize,
    cost: fn(&V) -> usize,
}

impl<V> ByteBudgetedLru<V> {
    fn new(capacity: usize, max_bytes: usize, cost: fn(&V) -> usize) -> Self {
        Self {
            entries: LruCache::new(NonZeroUsize::new(capacity.max(1)).unwrap()),
            bytes: 0,
            max_bytes,
            cost,
        }
    }

    fn get(&mut self, key: &str) -> Option<V>
    where
        V: Clone,
    {
        self.entries.get(key).cloned()
    }

    fn put(&mut self, key: String, value: V) {
        let value_cost = (self.cost)(&value);
        if value_cost > self.max_bytes {
            if let Some(old) = self.entries.pop(&key) {
                self.bytes = self.bytes.saturating_sub((self.cost)(&old));
            }
            return;
        }
        if let Some((_, old)) = self.entries.push(key, value) {
            self.bytes = self.bytes.saturating_sub((self.cost)(&old));
        }
        self.bytes = self.bytes.saturating_add(value_cost);
        while self.bytes > self.max_bytes {
            let Some((_, evicted)) = self.entries.pop_lru() else {
                self.bytes = 0;
                break;
            };
            self.bytes = self.bytes.saturating_sub((self.cost)(&evicted));
        }
    }
}

struct NegativeCache {
    entries: HashMap<String, Instant>,
}

impl NegativeCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    fn contains(&mut self, key: &str) -> bool {
        let Some(&recorded) = self.entries.get(key) else {
            return false;
        };
        if recorded.elapsed() < NEGATIVE_CACHE_TTL {
            true
        } else {
            self.entries.remove(key);
            false
        }
    }

    fn record(&mut self, key: String) {
        let now = Instant::now();
        self.entries
            .retain(|_, recorded| now.duration_since(*recorded) < NEGATIVE_CACHE_TTL);
        if self.entries.len() >= NEGATIVE_CACHE_MAX
            && !self.entries.contains_key(&key)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, recorded)| **recorded)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, now);
    }
}

pub struct IconLoader {
    cache: Arc<Mutex<ByteBudgetedLru<Arc<RgbaIcon>>>>,
    queue: Arc<Mutex<IconQueueState>>,
    notify_tx: mpsc::Sender<()>,
    preview_cache: Arc<Mutex<ByteBudgetedLru<PreviewBitmap>>>,
    preview_gen: Arc<AtomicU64>,
    preview_tx: mpsc::Sender<PreviewRequest>,
}

impl IconLoader {
    pub fn start(cache_dir: PathBuf) -> Self {
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            eprintln!("Icon disk cache unavailable: {err}");
        }
        let (loader, notify_rx, preview_rx) = Self::with_channels();
        let cache = Arc::clone(&loader.cache);
        let queue = Arc::clone(&loader.queue);
        if let Err(err) = std::thread::Builder::new()
            .name("wincast-icons".into())
            .spawn(move || icon_worker_loop(cache_dir, cache, queue, notify_rx))
        {
            eprintln!("Cannot start icon worker: {err}");
        }
        let preview_cache = Arc::clone(&loader.preview_cache);
        let preview_gen = Arc::clone(&loader.preview_gen);
        if let Err(err) = std::thread::Builder::new()
            .name("wincast-previews".into())
            .spawn(move || preview_worker_loop(preview_cache, preview_gen, preview_rx))
        {
            eprintln!("Cannot start preview worker: {err}");
        }
        loader
    }

    fn with_channels() -> (Self, mpsc::Receiver<()>, mpsc::Receiver<PreviewRequest>) {
        let cache = Arc::new(Mutex::new(ByteBudgetedLru::new(
            CACHE_CAPACITY,
            ICON_CACHE_BYTE_BUDGET,
            |icon: &Arc<RgbaIcon>| icon.rgba.len(),
        )));
        let queue = Arc::new(Mutex::new(IconQueueState::default()));
        let (notify_tx, notify_rx) = mpsc::channel::<()>();
        let preview_cache = Arc::new(Mutex::new(ByteBudgetedLru::new(
            PREVIEW_CACHE_CAPACITY,
            PREVIEW_CACHE_BYTE_BUDGET,
            |bmp: &PreviewBitmap| bmp.icon.rgba.len() + bmp.meta_text.len(),
        )));
        let preview_gen = Arc::new(AtomicU64::new(0));
        let (preview_tx, preview_rx) = mpsc::channel::<PreviewRequest>();
        let loader = Self {
            cache,
            queue,
            notify_tx,
            preview_cache,
            preview_gen,
            preview_tx,
        };
        (loader, notify_rx, preview_rx)
    }

    pub fn get_cached(&self, key: &str) -> Option<RgbaIcon> {
        self.get_cached_arc(key).map(|icon| (*icon).clone())
    }

    pub fn get_cached_arc(&self, key: &str) -> Option<Arc<RgbaIcon>> {
        let cache_key = normalize_icon_cache_key(key);
        self.cache.lock().ok()?.get(&cache_key)
    }

    pub fn request(&self, key: String, on_ready: Box<dyn FnOnce(Option<RgbaIcon>) + Send>) {
        let cache_key = normalize_icon_cache_key(&key);
        if let Some(hit) = self
            .cache
            .lock()
            .ok()
            .and_then(|mut cache| cache.get(&cache_key))
        {
            on_ready(Some((*hit).clone()));
            return;
        }

        let mut queue = match self.queue.lock() {
            Ok(queue) => queue,
            Err(_) => return on_ready(None),
        };
        if !queue.enqueue(key, cache_key, on_ready) {
            return;
        }
        if self.notify_tx.send(()).is_err() {
            // The receiver is gone permanently. Release the lock before running callbacks.
            let abandoned = std::mem::take(&mut *queue);
            drop(queue);
            for request in abandoned.pending {
                (request.on_ready)(None);
            }
            for callback in abandoned.followers.into_values().flatten() {
                callback(None);
            }
        }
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
        let key = preview_cache_key(path, max_dim);
        self.preview_cache.lock().ok()?.get(&key)
    }

    pub fn get_cached_png_preview_arc(&self, path: &Path, max_dim: u32) -> Option<Arc<RgbaIcon>> {
        let key = preview_cache_key(path, max_dim);
        self.preview_cache
            .lock()
            .ok()?
            .get(&key)
            .map(|bmp| Arc::clone(&bmp.icon))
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
        if let Err(mpsc::SendError(request)) = self.preview_tx.send(PreviewRequest {
            generation,
            path,
            max_dim,
            on_ready,
        }) {
            (request.on_ready)(generation, None);
        }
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
    cache: Arc<Mutex<ByteBudgetedLru<Arc<RgbaIcon>>>>,
    queue: Arc<Mutex<IconQueueState>>,
    notify_rx: mpsc::Receiver<()>,
) {
    prune_disk_cache(&cache_dir, DISK_CACHE_MAX_FILES, DISK_CACHE_MAX_BYTES);

    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let _com_guard = ComStaGuard(com_ok);
    let mut negative_cache = NegativeCache::new();

    while notify_rx.recv().is_ok() {
        let request = {
            let mut guard = match queue.lock() {
                Ok(guard) => guard,
                Err(_) => continue,
            };
            guard.pending.pop_front()
        };
        let Some(request) = request else {
            continue;
        };

        let icon = process_icon_request(
            &cache_dir,
            &cache,
            &mut negative_cache,
            &request.key,
            &request.cache_key,
        );

        let followers = match queue.lock() {
            Ok(mut guard) => {
                guard.in_flight.remove(&request.cache_key);
                guard
                    .followers
                    .remove(&request.cache_key)
                    .unwrap_or_default()
            }
            Err(_) => Vec::new(),
        };

        (request.on_ready)(icon.clone());
        for follower in followers {
            follower(icon.clone());
        }
    }
}

fn process_icon_request(
    cache_dir: &Path,
    cache: &Arc<Mutex<ByteBudgetedLru<Arc<RgbaIcon>>>>,
    negative_cache: &mut NegativeCache,
    key: &str,
    cache_key: &str,
) -> Option<RgbaIcon> {
    if let Some(hit) = cache.lock().ok().and_then(|mut guard| guard.get(cache_key)) {
        return Some((*hit).clone());
    }
    if negative_cache.contains(cache_key) {
        return None;
    }

    let is_png_thumb = key.starts_with(PNG_THUMB_PREFIX);
    let disk_path = disk_cache_path(cache_dir, cache_key);

    let mut loaded = load_png_file(&disk_path).map(|icon| {
        if is_png_thumb {
            icon
        } else {
            let (icon, resized) = shrink_shell_icon(icon);
            if resized {
                let _ = save_png_file(&disk_path, &icon);
            }
            icon
        }
    });

    if loaded.is_none() {
        loaded = if let Some(png_path) = key.strip_prefix(PNG_THUMB_PREFIX) {
            crate::core::load_png_rgba_scaled(Path::new(png_path), PNG_THUMB_MAX_PX).map(
                |(width, height, rgba, _, _)| RgbaIcon {
                    width,
                    height,
                    rgba,
                },
            )
        } else {
            extract_shell_icon(key).map(|icon| {
                let (icon, _) = shrink_shell_icon(icon);
                let _ = save_png_file(&disk_path, &icon);
                icon
            })
        };
    }

    if let Some(ref icon) = loaded {
        let arc = Arc::new(icon.clone());
        if let Ok(mut guard) = cache.lock() {
            guard.put(cache_key.to_string(), arc);
        }
    } else {
        negative_cache.record(cache_key.to_string());
    }
    loaded
}

fn shrink_shell_icon(icon: RgbaIcon) -> (RgbaIcon, bool) {
    if icon.width.max(icon.height) > SHELL_ICON_DOWNSCALE_THRESHOLD_PX {
        (
            resample_rgba_lanczos3(&icon, SHELL_ICON_CACHED_MAX_PX, false),
            true,
        )
    } else {
        (icon, false)
    }
}

fn preview_worker_loop(
    cache: Arc<Mutex<ByteBudgetedLru<PreviewBitmap>>>,
    latest_gen: Arc<AtomicU64>,
    rx: mpsc::Receiver<PreviewRequest>,
) {
    while let Ok(req) = rx.recv() {
        if req.generation != latest_gen.load(Ordering::SeqCst) {
            continue;
        }
        let cache_key = preview_cache_key(&req.path, req.max_dim);
        if let Some(hit) = cache.lock().ok().and_then(|mut c| c.get(&cache_key)) {
            if req.generation == latest_gen.load(Ordering::SeqCst) {
                (req.on_ready)(req.generation, Some(hit));
            }
            continue;
        }
        let loaded = crate::core::load_png_rgba_scaled(&req.path, req.max_dim).map(
            |(w, h, rgba, ow, oh)| PreviewBitmap {
                icon: Arc::new(RgbaIcon {
                    width: w,
                    height: h,
                    rgba,
                }),
                meta_text: crate::core::format_image_meta(&req.path, ow, oh),
            },
        );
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

fn preview_cache_key(path: &Path, max_dim: u32) -> String {
    format!("{}@{max_dim}", path.display())
}

fn disk_cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    let hash = blake3::hash(key.as_bytes()).to_hex();
    cache_dir.join(format!("v3_{hash}.png"))
}

pub(crate) fn prune_disk_cache(cache_dir: &Path, max_files: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut v3_files: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with("v1_") || name.starts_with("v2_") {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if name.ends_with(".tmp") {
            let stale = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > STALE_TMP_MAX_AGE);
            if stale {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if name.starts_with("v3_") && name.ends_with(".png") {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            v3_files.push((path, modified, meta.len()));
        }
    }

    v3_files.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut total_files = v3_files.len();
    let mut total_bytes: u64 = v3_files.iter().map(|(_, _, len)| *len).sum();
    for (path, _, len) in v3_files {
        if total_files <= max_files && total_bytes <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_files = total_files.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

fn starts_with_ignore_ascii_case(value: &str, prefix: &str) -> bool {
    value
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn is_local_fs_path(path: &str) -> bool {
    if path.starts_with("\\\\") || path.starts_with("//") {
        return false;
    }
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with('\\')
        || path.starts_with('/')
}

fn normalize_icon_cache_key(key: &str) -> String {
    extension_cache_key(key).unwrap_or_else(|| key.to_string())
}

fn extension_cache_key(key: &str) -> Option<String> {
    if key.starts_with(PNG_THUMB_PREFIX) || starts_with_ignore_ascii_case(key, "shell:") {
        return None;
    }
    let path = Path::new(key);
    if !path.is_absolute() && !key.contains('\\') && !key.contains('/') {
        return None;
    }
    let extension = path.extension()?.to_str()?;
    if extension.is_empty() {
        return None;
    }
    let ext_lower = format!(".{}", extension.to_ascii_lowercase());
    if EXCLUDED_EXTENSION_CACHE.contains(&ext_lower.as_str()) {
        return None;
    }
    if is_local_fs_path(key) && !path.is_file() {
        return None;
    }
    Some(format!("ext:{ext_lower}"))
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
    if path.starts_with("\\\\") || path.starts_with("//") {
        return false;
    }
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

static PNG_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn save_png_file(path: &Path, icon: &RgbaIcon) -> Option<()> {
    let counter = PNG_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("png.{}.{counter}.tmp", std::process::id()));
    let result = (|| -> Option<()> {
        let file = std::fs::File::create(&tmp).ok()?;
        let mut writer = BufWriter::new(file);
        {
            let mut encoder = png::Encoder::new(&mut writer, icon.width, icon.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut png_writer = encoder.write_header().ok()?;
            png_writer.write_image_data(&icon.rgba).ok()?;
            png_writer.finish().ok()?;
        }
        writer.flush().ok()?;
        std::fs::rename(&tmp, path).ok()?;
        Some(())
    })();
    if result.is_none() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn load_png_file(path: &Path) -> Option<RgbaIcon> {
    let file = std::fs::File::open(path).ok()?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::ALPHA | png::Transformations::STRIP_16,
    );
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width == 0 || height == 0 || width > MAX_CACHED_PNG_DIM || height > MAX_CACHED_PNG_DIM {
        return None;
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if expected_len > MAX_CACHED_PNG_RGBA_BYTES {
        return None;
    }
    let output_size = reader.output_buffer_size();
    if output_size == 0 || output_size > expected_len {
        return None;
    }
    let mut buf = vec![0u8; output_size];
    let info = reader.next_frame(&mut buf).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    if info.buffer_size() != expected_len || buf.len() < expected_len {
        return None;
    }
    buf.truncate(expected_len);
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
    let hdr_size = read_u32_le(dib, 0)? as usize;
    let width = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height_raw = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let bpp = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let comp = read_u32_le(dib, 16)?;
    let clr_used = read_u32_le(dib, 32)? as usize;
    if hdr_size < size_of::<BITMAPINFOHEADER>()
        || hdr_size > dib.len()
        || width <= 0
        || height_raw == 0
        || (bpp != 32 && bpp != 24)
        || (comp != BI_RGB.0 && comp != BI_BITFIELDS.0)
    {
        return None;
    }
    let (w, h) = (width as usize, height_raw.unsigned_abs() as usize);
    if w > MAX_DIB_DIM || h > MAX_DIB_DIM {
        return None;
    }
    let extra = if hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_BITFIELDS.0 {
        12
    } else if hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_RGB.0 {
        clr_used.checked_mul(4)?
    } else {
        0
    };
    let offset = hdr_size.checked_add(extra)?;
    let stride = w
        .checked_mul(usize::from(bpp))?
        .div_ceil(32)
        .checked_mul(4)?;
    let pixel_bytes = stride.checked_mul(h)?;
    let rgba_len = w.checked_mul(h)?.checked_mul(4)?;
    if rgba_len > MAX_DIB_RGBA_BYTES {
        return None;
    }
    if dib.len() < offset.checked_add(pixel_bytes)? {
        return None;
    }

    let default_r_mask = 0x00FF_0000u32;
    let default_g_mask = 0x0000_FF00u32;
    let default_b_mask = 0x0000_00FFu32;
    let (r_mask, g_mask, b_mask, a_mask) = if hdr_size >= size_of::<BITMAPINFOHEADER>() + 16 {
        let r = read_u32_le(dib, 40).unwrap_or(0);
        let g = read_u32_le(dib, 44).unwrap_or(0);
        let b = read_u32_le(dib, 48).unwrap_or(0);
        let a = read_u32_le(dib, 52).unwrap_or(0);
        if r != 0 || g != 0 || b != 0 {
            (r, g, b, a)
        } else {
            (default_r_mask, default_g_mask, default_b_mask, a)
        }
    } else if hdr_size >= size_of::<BITMAPINFOHEADER>() + 12
        || (hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_BITFIELDS.0)
    {
        let r = read_u32_le(dib, 40).unwrap_or(0);
        let g = read_u32_le(dib, 44).unwrap_or(0);
        let b = read_u32_le(dib, 48).unwrap_or(0);
        if r != 0 || g != 0 || b != 0 {
            (r, g, b, 0)
        } else {
            (default_r_mask, default_g_mask, default_b_mask, 0)
        }
    } else {
        (default_r_mask, default_g_mask, default_b_mask, 0)
    };

    let mut rgba = vec![0u8; rgba_len];
    let step = if bpp == 32 { 4 } else { 3 };
    for row in 0..h {
        let src_row = if height_raw < 0 { row } else { h - 1 - row };
        let src = &dib[offset + src_row * stride..offset + (src_row + 1) * stride];
        let dst = &mut rgba[row * w * 4..(row + 1) * w * 4];
        for x in 0..w {
            if bpp == 32 {
                let pixel = u32::from_le_bytes(src[x * 4..x * 4 + 4].try_into().ok()?);
                let alpha = if a_mask != 0 {
                    channel_from_mask(pixel, a_mask)
                } else {
                    255
                };
                dst[x * 4..x * 4 + 4].copy_from_slice(&[
                    channel_from_mask(pixel, r_mask),
                    channel_from_mask(pixel, g_mask),
                    channel_from_mask(pixel, b_mask),
                    alpha,
                ]);
            } else {
                dst[x * 4..x * 4 + 4].copy_from_slice(&[
                    src[x * step + 2],
                    src[x * step + 1],
                    src[x * step],
                    255,
                ]);
            }
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().ok()?.write_image_data(&rgba).ok()?;
    Some((out, w as u32, h as u32))
}

fn read_u32_le(dib: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes = dib.get(offset..end)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn channel_from_mask(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    if bits == 0 {
        return 0;
    }
    let value = (pixel & mask) >> shift;
    if bits >= 8 {
        (value >> (bits - 8)) as u8
    } else {
        ((value * 255) / ((1u32 << bits) - 1)) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::BITMAPV5HEADER;

    #[test]
    fn disconnected_workers_complete_requests_without_holding_queue_lock() {
        let (loader, notify_rx, preview_rx) = IconLoader::with_channels();
        let (tx, rx) = mpsc::channel();
        let callback = || -> IconCallback {
            let queue = Arc::clone(&loader.queue);
            let tx = tx.clone();
            Box::new(move |icon| {
                assert!(queue.try_lock().is_ok());
                assert!(icon.is_none());
                tx.send(()).unwrap();
            })
        };
        loader.request("first.exe".into(), callback());
        loader.request("first.exe".into(), callback());
        drop(notify_rx);
        loader.request("second.exe".into(), callback());
        assert_eq!(rx.try_iter().count(), 3);
        assert!(loader.queue.lock().unwrap().in_flight.is_empty());
        drop(preview_rx);
        let generation = loader.next_preview_gen();
        loader.request_png_preview(
            generation,
            PathBuf::new(),
            128,
            Box::new(move |g, bmp| {
                assert_eq!(g, generation);
                assert!(bmp.is_none());
                tx.send(()).unwrap();
            }),
        );
        rx.try_recv().unwrap();
    }

    #[test]
    fn icon_queue_followers_and_overflow() {
        let mut queue = IconQueueState::default();
        let add = |queue: &mut IconQueueState, key: &str| {
            queue.enqueue(key.into(), normalize_icon_cache_key(key), Box::new(|_| {}))
        };
        assert!(add(&mut queue, r"\\server\share\a.TXT"));
        assert!(!add(&mut queue, r"\\server\share\b.txt"));
        assert_eq!(queue.pending.len(), 1);
        assert_eq!(queue.followers["ext:.txt"].len(), 1);
        for i in 1..128 {
            assert!(add(&mut queue, &format!("{i}.exe")));
        }
        assert_eq!(queue.pending[0].cache_key, "ext:.txt");
        assert!(add(&mut queue, "128.exe"));
        assert_eq!(queue.pending.len(), 128);
        assert_eq!(queue.pending[0].key, "1.exe");
        assert_eq!(queue.in_flight.len(), 128);
        assert!(!queue.in_flight.contains("ext:.txt"));
        assert!(!queue.followers.contains_key("ext:.txt"));
    }

    #[test]
    fn dib_rejects_invalid_layouts() {
        let mut dib = vec![0; 40];
        dib[..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1i32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&[3, 2, 1, 99, 6, 5, 4, 88]);
        for (height, expected) in [
            (-2i32, [1, 2, 3, 255, 4, 5, 6, 255]),
            (2, [4, 5, 6, 255, 1, 2, 3, 255]),
        ] {
            dib[8..12].copy_from_slice(&height.to_le_bytes());
            let (png, w, h) = dib_to_png(&dib).unwrap();
            assert_eq!((w, h), (1, 2));
            let mut reader = png::Decoder::new(&png[..]).read_info().unwrap();
            let mut pixels = [0; 8];
            reader.next_frame(&mut pixels).unwrap();
            assert_eq!(pixels, expected);
            assert!(dib_to_png(&dib[..dib.len() - 1]).is_none());
        }
        for (offset, value) in [
            (0, 39u32),
            (0, 49),
            (32, u32::MAX),
            (16, BI_BITFIELDS.0),
            (4, 16_385),
            (8, 16_385),
            (8, i32::MIN as u32),
        ] {
            let mut invalid = dib.clone();
            invalid[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(
                dib_to_png(&invalid).is_none(),
                "offset {offset}, value {value}"
            );
        }
    }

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
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
            ],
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
    fn dibv5_honors_bitfields_masks_and_forces_opaque_without_alpha_mask() {
        let build = |pixel: [u8; 4], r: u32, g: u32, b: u32, a: u32| {
            let header = BITMAPV5HEADER {
                bV5Size: size_of::<BITMAPV5HEADER>() as u32,
                bV5Width: 1,
                bV5Height: -1,
                bV5Planes: 1,
                bV5BitCount: 32,
                bV5Compression: BI_BITFIELDS,
                bV5RedMask: r,
                bV5GreenMask: g,
                bV5BlueMask: b,
                bV5AlphaMask: a,
                ..Default::default()
            };
            let mut dib = unsafe {
                std::slice::from_raw_parts(
                    (&header as *const BITMAPV5HEADER).cast::<u8>(),
                    size_of::<BITMAPV5HEADER>(),
                )
            }
            .to_vec();
            dib.extend_from_slice(&pixel);
            dib
        };
        let decode_pixel = |dib: &[u8]| -> Vec<u8> {
            let (png_bytes, w, h) = dibv5_to_png(dib).unwrap();
            assert_eq!((w, h), (1, 1));
            let mut reader = png::Decoder::new(&png_bytes[..]).read_info().unwrap();
            let mut buf = vec![0u8; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf).unwrap();
            buf[..info.buffer_size()].to_vec()
        };

        // RGBA byte order with an explicit alpha mask keeps the alpha channel.
        let rgba_dib = build(
            [10, 20, 30, 40],
            0x0000_00FF,
            0x0000_FF00,
            0x00FF_0000,
            0xFF00_0000,
        );
        assert_eq!(decode_pixel(&rgba_dib), vec![10, 20, 30, 40]);

        // Zero alpha mask means the alpha byte is meaningless and must be forced opaque.
        let opaque_dib = build([30, 20, 10, 0], 0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0);
        assert_eq!(decode_pixel(&opaque_dib), vec![10, 20, 30, 255]);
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
        assert_eq!(
            &buf[..info.buffer_size()],
            &[30, 20, 10, 255, 60, 50, 40, 255]
        );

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
                assert!(
                    px[0] >= 250 && px[1] >= 250 && px[2] >= 250,
                    "dark halo on edge: {px:?}"
                );
            }
        }
        assert!(
            semi_count >= 40,
            "expected smooth anti-aliased edge pixels, got {semi_count}"
        );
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
        assert_eq!(
            &up.rgba[(42 * 84 + 42) * 4..(42 * 84 + 42) * 4 + 4],
            &[64, 160, 240, 255]
        );
    }

    #[test]
    fn unc_app_icon_paths_are_not_treated_as_local() {
        assert!(!is_local_app_icon_path(r"\\server\share\app.exe"));
        assert!(!is_local_app_icon_path(r"\\server\share\shortcut.lnk"));
        assert!(is_local_app_icon_path(r"C:\Program Files\App\app.exe"));
        assert!(is_local_app_icon_path(
            "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        ));
    }

    #[test]
    fn extension_cache_groups_general_files_but_keeps_apps_and_images_per_path() {
        let dir = std::env::temp_dir().join(format!("wincast-ext-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let rs_file = dir.join("sample.RS");
        std::fs::write(&rs_file, b"fn main() {}").unwrap();
        assert_eq!(
            extension_cache_key(&rs_file.to_string_lossy()),
            Some("ext:.rs".to_string())
        );

        let exe_file = dir.join("app.EXE");
        std::fs::write(&exe_file, b"x").unwrap();
        assert_eq!(extension_cache_key(&exe_file.to_string_lossy()), None);

        let image_file = dir.join("photo.PNG");
        std::fs::write(&image_file, b"x").unwrap();
        assert_eq!(extension_cache_key(&image_file.to_string_lossy()), None);

        let folder = dir.join("folder.rs");
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(extension_cache_key(&folder.to_string_lossy()), None);

        assert_eq!(
            extension_cache_key(r"\\server\share\notes.txt"),
            Some("ext:.txt".to_string())
        );
        assert_eq!(
            extension_cache_key("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_disk_cache_removes_legacy_files_and_enforces_file_budget() {
        let dir = std::env::temp_dir().join(format!("wincast-prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("v1_old.png"), b"legacy").unwrap();
        std::fs::write(dir.join("v2_old.png"), b"legacy").unwrap();
        for name in ["v3_a.png", "v3_b.png", "v3_c.png", "v3_d.png"] {
            std::fs::write(dir.join(name), b"0123456789").unwrap();
        }

        prune_disk_cache(&dir, 2, 1024);
        assert!(!dir.join("v1_old.png").exists());
        assert!(!dir.join("v2_old.png").exists());
        let remaining = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("v3_"))
            .count();
        assert_eq!(remaining, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lru_capacity_accounting() {
        let mut cache = ByteBudgetedLru::new(2, 100, Vec::<u8>::len);
        for key in ["a", "b", "c"] {
            cache.put(key.into(), vec![0; 10]);
        }
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.bytes, 20);
        assert!(cache.get("a").is_none());
        cache.put("b".into(), vec![0; 90]);
        assert_eq!(cache.bytes, 100);
        assert!(cache.get("c").is_some());
    }

    #[test]
    fn byte_budgeted_lru_evicts_least_recently_used_entries() {
        let mut cache: ByteBudgetedLru<Arc<RgbaIcon>> =
            ByteBudgetedLru::new(16, 100, |icon: &Arc<RgbaIcon>| icon.rgba.len());
        let make = |seed: u8| {
            Arc::new(RgbaIcon {
                width: 2,
                height: 2,
                rgba: vec![seed; 16],
            })
        };
        for (idx, key) in ["a", "b", "c", "d", "e", "f"].into_iter().enumerate() {
            cache.put(key.to_string(), make(idx as u8));
        }
        assert!(cache.get("a").is_some());
        cache.put("g".to_string(), make(7));
        assert!(cache.get("b").is_none());
        assert!(cache.get("a").is_some());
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
        assert_eq!(
            &thumb.rgba[(40 * 128 + 64) * 4..(40 * 128 + 64) * 4 + 4],
            &[42, 128, 220, 255]
        );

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
        let got_thumb = rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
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
