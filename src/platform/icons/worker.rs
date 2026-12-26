use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::cache::{ByteBudgetedLru, NegativeCache, normalize_icon_cache_key};
use super::disk::{disk_cache_path, load_png_file, save_png_file};
use super::helper::ShellIcons;
use super::shell::shrink_shell_icon;
use super::{PNG_THUMB_PREFIX, PreviewBitmap, RgbaIcon, prune_disk_cache};

const CACHE_CAPACITY: usize = 256;
const PREVIEW_CACHE_CAPACITY: usize = 16;
const ICON_CACHE_BYTE_BUDGET: usize = 8 * 1024 * 1024;
const PREVIEW_CACHE_BYTE_BUDGET: usize = 16 * 1024 * 1024;
const PNG_THUMB_MAX_PX: u32 = 128;
const ICON_PENDING_CAP: usize = 128;
const DISK_CACHE_MAX_FILES: usize = 256;
const DISK_CACHE_MAX_BYTES: u64 = 8 * 1024 * 1024;
const HELPER_IDLE: Duration = Duration::from_secs(15);

struct IconRequest {
    key: String,
    cache_key: String,
    on_ready: IconCallback,
}

struct PreviewRequest {
    generation: u64,
    path: PathBuf,
    max_dim: u32,
    on_ready: Box<dyn FnOnce(u64, Option<PreviewBitmap>) + Send>,
}

pub type IconCallback = Box<dyn FnOnce(Option<Arc<RgbaIcon>>) + Send>;

#[derive(Default)]
struct IconQueueState {
    pending: VecDeque<IconRequest>,
    in_flight: HashSet<String>,
    followers: HashMap<String, Vec<IconCallback>>,
}

impl IconQueueState {
    fn enqueue(&mut self, key: String, cache_key: String, on_ready: IconCallback) -> bool {
        if self.in_flight.contains(&cache_key) {
            self.followers.entry(cache_key).or_default().push(on_ready);
            return false;
        }
        if self.pending.len() == ICON_PENDING_CAP {
            self.forget_oldest(1);
        }
        self.in_flight.insert(cache_key.clone());
        self.pending.push_back(IconRequest {
            key,
            cache_key,
            on_ready,
        });
        true
    }

    fn forget_oldest(&mut self, count: usize) {
        for dropped in self.pending.drain(..count) {
            self.in_flight.remove(&dropped.cache_key);
            self.followers.remove(&dropped.cache_key);
        }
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

    pub fn get_cached(&self, key: &str) -> Option<Arc<RgbaIcon>> {
        let cache_key = normalize_icon_cache_key(key);
        self.cache.lock().ok()?.get(&cache_key)
    }

    pub fn request(&self, key: String, on_ready: IconCallback) {
        let cache_key = normalize_icon_cache_key(&key);
        if let Some(hit) = self
            .cache
            .lock()
            .ok()
            .and_then(|mut cache| cache.get(&cache_key))
        {
            on_ready(Some(hit));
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

    /// Drops what was asked for but not started. New results replace the rows it was meant for,
    /// and those ask again for the icons they need.
    pub fn forget_waiting(&self) {
        if let Ok(mut queue) = self.queue.lock() {
            let waiting = queue.pending.len();
            queue.forget_oldest(waiting);
        }
    }

    pub fn get_cached_png_thumb(&self, path: &Path) -> Option<Arc<RgbaIcon>> {
        let key = format!("{PNG_THUMB_PREFIX}{}", path.display());
        self.get_cached(&key)
    }

    pub fn request_png_thumb(&self, path: PathBuf, on_ready: IconCallback) {
        let key = format!("{PNG_THUMB_PREFIX}{}", path.display());
        self.request(key, on_ready);
    }

    /// Previews are large and quick to load again, unlike icons.
    pub fn release_previews(&self) {
        if let Ok(mut cache) = self.preview_cache.lock() {
            cache.clear();
        }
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

    let mut shell = ShellIcons::new();
    let mut negative_cache = NegativeCache::new();

    loop {
        let next = if shell.has_helper() {
            notify_rx.recv_timeout(HELPER_IDLE)
        } else {
            notify_rx.recv().map_err(Into::into)
        };
        match next {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                shell.rest();
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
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
            &mut shell,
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
    shell: &mut ShellIcons,
    cache_dir: &Path,
    cache: &Arc<Mutex<ByteBudgetedLru<Arc<RgbaIcon>>>>,
    negative_cache: &mut NegativeCache,
    key: &str,
    cache_key: &str,
) -> Option<Arc<RgbaIcon>> {
    if let Some(hit) = cache.lock().ok().and_then(|mut guard| guard.get(cache_key)) {
        return Some(hit);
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
            shell.fetch(key).inspect(|icon| {
                let _ = save_png_file(&disk_path, icon);
            })
        };
    }

    let Some(icon) = loaded.map(Arc::new) else {
        negative_cache.record(cache_key.to_string());
        return None;
    };
    if let Ok(mut guard) = cache.lock() {
        guard.put(cache_key.to_string(), Arc::clone(&icon));
    }
    Some(icon)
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
        queue.forget_oldest(127);
        assert_eq!(queue.in_flight.len(), 1);
        assert!(add(&mut queue, "1.exe"));
        assert!(!add(&mut queue, "128.exe"));
    }
}
