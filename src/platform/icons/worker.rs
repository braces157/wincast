use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use crate::platform::launch::ComApartmentGuard;

use super::cache::{ByteBudgetedLru, NegativeCache, normalize_icon_cache_key};
use super::disk::{disk_cache_path, load_png_file, save_png_file};
use super::shell::extract_shell_icon;
use super::{PNG_THUMB_PREFIX, PreviewBitmap, RgbaIcon, prune_disk_cache, resample_rgba_lanczos3};

const CACHE_CAPACITY: usize = 256;
const PREVIEW_CACHE_CAPACITY: usize = 16;
const ICON_CACHE_BYTE_BUDGET: usize = 8 * 1024 * 1024;
const PREVIEW_CACHE_BYTE_BUDGET: usize = 16 * 1024 * 1024;
const SHELL_ICON_DOWNSCALE_THRESHOLD_PX: u32 = 96;
const SHELL_ICON_CACHED_MAX_PX: u32 = 64;
const PNG_THUMB_MAX_PX: u32 = 128;
const ICON_PENDING_CAP: usize = 128;
const DISK_CACHE_MAX_FILES: usize = 256;
const DISK_CACHE_MAX_BYTES: u64 = 8 * 1024 * 1024;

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

fn icon_worker_loop(
    cache_dir: PathBuf,
    cache: Arc<Mutex<ByteBudgetedLru<Arc<RgbaIcon>>>>,
    queue: Arc<Mutex<IconQueueState>>,
    notify_rx: mpsc::Receiver<()>,
) {
    prune_disk_cache(&cache_dir, DISK_CACHE_MAX_FILES, DISK_CACHE_MAX_BYTES);

    let apartment = ComApartmentGuard::init_sta()
        .inspect_err(|err| {
            eprintln!("Shell icon extraction unavailable: {err}");
        })
        .ok();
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
            apartment.as_ref(),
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
    apartment: Option<&ComApartmentGuard>,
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
            apartment.and_then(|_| extract_shell_icon(key)).map(|icon| {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
