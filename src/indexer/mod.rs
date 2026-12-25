pub mod arena;
pub mod ntfs_usn;
pub mod query;
pub mod service;
pub mod walker;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::indexer::arena::{FileArena, FileHit};
use crate::indexer::service::{
    ServiceStatusInfo, query_service_search, query_service_status, trigger_service_rebuild,
};
use crate::indexer::walker::{
    LiveWatcherGroup, WalkPace, discover_default_roots, walk_roots_parallel_with_excludes,
};

const SERVICE_PROBE_INTERVAL: Duration = Duration::from_secs(15);
const IDLE_PROBE_INTERVAL: Duration = Duration::from_secs(60);
/// The saved index only bridges the walk at the next start, so it may be a little old.
/// Each save writes the whole file.
const SNAPSHOT_DEBOUNCE: Duration = Duration::from_secs(30 * 60);
const SNAPSHOT_QUIET_PERIOD: Duration = Duration::from_secs(15);
const IDLE_WAIT_INTERVAL: Duration = Duration::from_secs(5);
/// Missed changes are common while a big build or install runs, so walking again waits for
/// a quiet moment and may take at most this share of the time.
const MISSED_CHANGES_QUIET_PERIOD: Duration = Duration::from_secs(10);
const MIN_REWALK_INTERVAL: Duration = Duration::from_secs(60);
const REWALK_COST_FACTOR: u32 = 20;

#[derive(Default)]
struct ServiceCache {
    checked_at: Option<Instant>,
    status: Option<ServiceStatusInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexStatusSummary {
    pub status_text: String,
    pub file_count: u64,
    pub is_ntfs_service: bool,
    pub is_indexing: bool,
}

#[derive(Debug, Clone, Default)]
struct IndexerConfig {
    custom_roots: Option<Vec<PathBuf>>,
    extra_excludes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexBackendStatus {
    NtfsService {
        count: u64,
        volumes: Vec<char>,
        ready: bool,
    },
    LocalIndexing {
        indexed_so_far: usize,
        cached_count: usize,
    },
    LocalReady {
        count: usize,
        roots: Vec<String>,
    },
}

impl IndexBackendStatus {
    pub fn short_label(&self) -> String {
        match self {
            Self::NtfsService {
                count,
                volumes,
                ready,
            } => {
                let vols: String = volumes
                    .iter()
                    .map(|c| format!("{c}:"))
                    .collect::<Vec<_>>()
                    .join(" ");
                if *ready {
                    format!("NTFS Live ({vols}) · {} items", format_count(*count))
                } else {
                    "NTFS Service scanning…".into()
                }
            }
            Self::LocalIndexing {
                indexed_so_far,
                cached_count,
            } => {
                let shown = (*indexed_so_far).max(*cached_count);
                format!(
                    "Indexing local drives… ({} items)",
                    format_count(shown as u64)
                )
            }
            Self::LocalReady { count, .. } => {
                format!("Native Index · {} items", format_count(*count as u64))
            }
        }
    }

    pub fn is_ntfs_service(&self) -> bool {
        matches!(self, Self::NtfsService { .. })
    }
}

pub struct FileIndexManager {
    arena: Arc<RwLock<FileArena>>,
    snapshot_path: PathBuf,
    enable_service_probe: bool,
    config: Arc<RwLock<IndexerConfig>>,
    stop: Arc<AtomicBool>,
    rebuild_requested: Arc<AtomicBool>,
    indexing: Arc<AtomicBool>,
    progress_count: Arc<AtomicUsize>,
    service_cache: Arc<Mutex<ServiceCache>>,
    wake: Arc<(Mutex<u64>, Condvar)>,
    bg_thread: Mutex<Option<JoinHandle<()>>>,
}

impl FileIndexManager {
    pub fn start(snapshot_path: PathBuf) -> Self {
        Self::start_inner(snapshot_path, None, Vec::new(), true)
    }

    pub fn start_configured(
        snapshot_path: PathBuf,
        custom_roots: Vec<PathBuf>,
        extra_excludes: Vec<String>,
    ) -> Self {
        let roots = (!custom_roots.is_empty()).then_some(custom_roots);
        Self::start_inner(snapshot_path, roots, extra_excludes, true)
    }

    pub fn start_for_roots(snapshot_path: PathBuf, custom_roots: Vec<PathBuf>) -> Self {
        Self::start_inner(snapshot_path, Some(custom_roots), Vec::new(), false)
    }

    fn start_inner(
        snapshot_path: PathBuf,
        custom_roots: Option<Vec<PathBuf>>,
        extra_excludes: Vec<String>,
        enable_service_probe: bool,
    ) -> Self {
        let arena = Arc::new(RwLock::new(FileArena::new()));
        let config = Arc::new(RwLock::new(IndexerConfig {
            custom_roots,
            extra_excludes,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let rebuild_requested = Arc::new(AtomicBool::new(false));
        let indexing = Arc::new(AtomicBool::new(false));
        let progress_count = Arc::new(AtomicUsize::new(0));
        let dirty = Arc::new(AtomicBool::new(false));
        let service_cache = Arc::new(Mutex::new(ServiceCache::default()));
        let wake = Arc::new((Mutex::new(0u64), Condvar::new()));

        let arena_c = Arc::clone(&arena);
        let config_c = Arc::clone(&config);
        let snap_c = snapshot_path.clone();
        let stop_c = Arc::clone(&stop);
        let rebuild_c = Arc::clone(&rebuild_requested);
        let indexing_c = Arc::clone(&indexing);
        let progress_c = Arc::clone(&progress_count);
        let dirty_c = Arc::clone(&dirty);
        let service_cache_c = Arc::clone(&service_cache);
        let wake_c = Arc::clone(&wake);

        let bg = thread::Builder::new()
            .name("wincast-file-indexer".into())
            .spawn(move || {
                local_indexer_loop(
                    arena_c,
                    config_c,
                    snap_c,
                    enable_service_probe,
                    stop_c,
                    rebuild_c,
                    indexing_c,
                    progress_c,
                    dirty_c,
                    service_cache_c,
                    wake_c,
                );
            })
            .ok();

        Self {
            arena,
            snapshot_path,
            enable_service_probe,
            config,
            stop,
            rebuild_requested,
            indexing,
            progress_count,
            service_cache,
            wake,
            bg_thread: Mutex::new(bg),
        }
    }

    pub fn reconfigure(&self, custom_roots: Vec<PathBuf>, extra_excludes: Vec<String>) {
        if let Ok(mut guard) = self.config.write() {
            guard.custom_roots = (!custom_roots.is_empty()).then_some(custom_roots);
            guard.extra_excludes = extra_excludes;
        }
        self.trigger_rebuild();
    }

    pub fn search<F>(
        &self,
        query: &str,
        limit: usize,
        is_cancelled: F,
    ) -> (Vec<FileHit>, IndexBackendStatus)
    where
        F: Fn() -> bool,
    {
        if let Some(svc) = self.cached_service_status(false)
            && svc.ready
        {
            if let Some(hits) = query_service_search(query, limit).or_else(|| {
                thread::sleep(Duration::from_millis(20));
                query_service_search(query, limit)
            }) {
                return (
                    hits,
                    IndexBackendStatus::NtfsService {
                        count: svc.indexed_count,
                        volumes: svc.volumes,
                        ready: svc.ready,
                    },
                );
            }
            // A rebuild can start after the last probe. Refresh promptly so
            // the background loop can reload the snapshot and resume watching.
            self.cached_service_status(true);
            self.notify_wake();
        }

        let hits = self
            .arena
            .read()
            .map(|a| a.search(query, limit, is_cancelled))
            .unwrap_or_default();
        (hits, self.local_status())
    }

    pub fn status(&self) -> IndexBackendStatus {
        if let Some(svc) = self.cached_service_status(false) {
            return IndexBackendStatus::NtfsService {
                count: svc.indexed_count,
                volumes: svc.volumes,
                ready: svc.ready,
            };
        }
        self.local_status()
    }

    fn local_status(&self) -> IndexBackendStatus {
        let (count, roots) = self
            .arena
            .read()
            .map(|a| (a.alive_count(), a.roots.clone()))
            .unwrap_or((0, Vec::new()));
        if self.indexing.load(Ordering::Relaxed) {
            IndexBackendStatus::LocalIndexing {
                indexed_so_far: self.progress_count.load(Ordering::Relaxed),
                cached_count: count,
            }
        } else {
            IndexBackendStatus::LocalReady { count, roots }
        }
    }

    pub fn status_summary(&self) -> IndexStatusSummary {
        let st = self.status();
        let status_text = st.short_label();
        match st {
            IndexBackendStatus::NtfsService { count, ready, .. } => IndexStatusSummary {
                status_text,
                file_count: count,
                is_ntfs_service: true,
                is_indexing: !ready,
            },
            IndexBackendStatus::LocalIndexing {
                indexed_so_far,
                cached_count,
            } => IndexStatusSummary {
                status_text,
                file_count: indexed_so_far.max(cached_count) as u64,
                is_ntfs_service: false,
                is_indexing: true,
            },
            IndexBackendStatus::LocalReady { count, .. } => IndexStatusSummary {
                status_text,
                file_count: count as u64,
                is_ntfs_service: false,
                is_indexing: false,
            },
        }
    }

    pub fn is_ntfs_service_active(&self) -> bool {
        self.cached_service_status(false).is_some()
    }

    pub fn is_ntfs_active_cached(&self) -> bool {
        // The enable/disable command needs to know if the service is running,
        // including while it is rebuilding and cannot handle searches.
        self.service_cache
            .lock()
            .is_ok_and(|cache| cache.status.is_some())
    }

    pub fn trigger_rebuild(&self) {
        if let Some(svc) = self.cached_service_status(true)
            && svc.ready
            && trigger_service_rebuild()
        {
            self.cached_service_status(true);
            self.notify_wake();
            return;
        }
        self.rebuild_requested.store(true, Ordering::SeqCst);
        self.notify_wake();
    }

    pub fn probe_service_now(&self) -> Option<ServiceStatusInfo> {
        self.cached_service_status(true)
    }

    pub fn snapshot_path(&self) -> &PathBuf {
        &self.snapshot_path
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.notify_wake();
        if let Ok(mut guard) = self.bg_thread.lock()
            && let Some(h) = guard.take()
        {
            let _ = h.join();
        }
    }

    fn cached_service_status(&self, force: bool) -> Option<ServiceStatusInfo> {
        if !self.enable_service_probe {
            return None;
        }
        if !force
            && let Ok(guard) = self.service_cache.lock()
            && let Some(checked_at) = guard.checked_at
            && checked_at.elapsed() < SERVICE_PROBE_INTERVAL
        {
            return guard.status.clone();
        }
        let fresh = query_service_status();
        update_service_cache(&self.service_cache, fresh.clone());
        fresh
    }

    fn notify_wake(&self) {
        let (lock, cvar) = &*self.wake;
        let mut generation = lock.lock().unwrap_or_else(|e| e.into_inner());
        *generation = generation.wrapping_add(1);
        cvar.notify_all();
    }
}

impl Drop for FileIndexManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn local_indexer_loop(
    arena: Arc<RwLock<FileArena>>,
    config: Arc<RwLock<IndexerConfig>>,
    snapshot_path: PathBuf,
    enable_service_probe: bool,
    stop: Arc<AtomicBool>,
    rebuild_requested: Arc<AtomicBool>,
    indexing: Arc<AtomicBool>,
    progress_count: Arc<AtomicUsize>,
    dirty: Arc<AtomicBool>,
    service_cache: Arc<Mutex<ServiceCache>>,
    wake: Arc<(Mutex<u64>, Condvar)>,
) {
    let mut watcher: Option<LiveWatcherGroup> = None;
    let mut first_pass = true;
    let mut last_flush = Instant::now();
    let mut last_service_probe: Option<Instant> = None;
    let mut using_service = false;
    let mut seen_wake_generation = 0u64;
    let mut missed_changes = false;
    let mut next_rewalk = Instant::now();

    if enable_service_probe {
        let fresh = query_service_status();
        last_service_probe = Some(Instant::now());
        using_service = service_ready(fresh.as_ref());
        update_service_cache(&service_cache, fresh);
    }

    // A reachable service can still be scanning or retrying a failed scan.
    if !using_service
        && let Ok(cached) = FileArena::load_snapshot(&snapshot_path)
        && let Ok(mut guard) = arena.write()
    {
        *guard = cached;
    }

    while !stop.load(Ordering::Relaxed) {
        if let Some(watcher) = &watcher {
            missed_changes |= watcher.take_rescan_requested();
        }
        let rewalk_now = missed_changes
            && Instant::now() >= next_rewalk
            && watcher
                .as_ref()
                .is_none_or(|w| w.last_activity().elapsed() >= MISSED_CHANGES_QUIET_PERIOD);
        let rebuild_now = rebuild_requested.swap(false, Ordering::SeqCst) || rewalk_now;

        if enable_service_probe {
            let probe_due = last_service_probe
                .map(|probed_at| probed_at.elapsed() >= IDLE_PROBE_INTERVAL)
                .unwrap_or(true)
                || rebuild_now
                || using_service
                    != service_cache
                        .lock()
                        .is_ok_and(|cache| service_ready(cache.status.as_ref()));
            if probe_due {
                let fresh = query_service_status();
                last_service_probe = Some(Instant::now());
                let now_active = service_ready(fresh.as_ref());
                update_service_cache(&service_cache, fresh);
                if now_active != using_service {
                    using_service = now_active;
                    if using_service {
                        if let Some(w) = watcher.take() {
                            w.stop();
                        }
                        if dirty.load(Ordering::Acquire) {
                            save_snapshot_now(&arena, &snapshot_path, &dirty);
                        }
                        if let Ok(mut guard) = arena.write() {
                            *guard = FileArena::new();
                        }
                        dirty.store(false, Ordering::Release);
                    } else if let Ok(cached) = FileArena::load_snapshot(&snapshot_path)
                        && let Ok(mut guard) = arena.write()
                    {
                        *guard = cached;
                    }
                    first_pass = true;
                }
            }
        }

        if using_service {
            if rebuild_now && !stop.load(Ordering::Relaxed) {
                let _ = trigger_service_rebuild();
            }
        } else if first_pass || rebuild_now {
            first_pass = false;
            if let Some(w) = watcher.take() {
                w.stop();
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let (roots, extra_excludes) = config
                .read()
                .map(|c| {
                    (
                        c.custom_roots
                            .clone()
                            .unwrap_or_else(discover_default_roots),
                        c.extra_excludes.clone(),
                    )
                })
                .unwrap_or_else(|_| (discover_default_roots(), Vec::new()));
            indexing.store(true, Ordering::SeqCst);
            missed_changes = false;
            let started = Instant::now();
            let has_index = arena.read().is_ok_and(|arena| arena.alive_count() > 0);
            let pace = if has_index {
                WalkPace::Background
            } else {
                WalkPace::Full
            };
            let fresh = walk_roots_parallel_with_excludes(
                &roots,
                &extra_excludes,
                &stop,
                &progress_count,
                pace,
            );
            let pause = (started.elapsed() * REWALK_COST_FACTOR).max(MIN_REWALK_INTERVAL);
            next_rewalk = Instant::now() + pause;
            if !stop.load(Ordering::Relaxed) {
                let saved_fresh = fresh.save_snapshot(&snapshot_path).is_ok();
                watcher = Some(publish_with_watchers(
                    &arena,
                    &dirty,
                    fresh,
                    saved_fresh,
                    || {
                        LiveWatcherGroup::start_with_excludes(
                            &roots,
                            &extra_excludes,
                            Arc::clone(&arena),
                            Arc::clone(&dirty),
                        )
                    },
                ));
                last_flush = Instant::now();
            }
            indexing.store(false, Ordering::SeqCst);
        }

        if !using_service && dirty.load(Ordering::Acquire) {
            let quiet = watcher
                .as_ref()
                .map(|w| w.last_activity().elapsed() >= SNAPSHOT_QUIET_PERIOD)
                .unwrap_or(true);
            if last_flush.elapsed() >= SNAPSHOT_DEBOUNCE && quiet {
                let _ = save_snapshot_now(&arena, &snapshot_path, dirty.as_ref());
                last_flush = Instant::now();
            }
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }
        // The service does all the work, and a search that it does not answer wakes this up.
        let wait = match using_service {
            true => IDLE_PROBE_INTERVAL,
            false => IDLE_WAIT_INTERVAL,
        };
        wait_for_wake(wake.as_ref(), &mut seen_wake_generation, wait);
    }

    if let Some(w) = watcher.take() {
        w.stop();
    }
    if dirty.load(Ordering::Acquire) {
        let _ = save_snapshot_now(&arena, &snapshot_path, dirty.as_ref());
    }
}

fn publish_with_watchers<T>(
    arena: &RwLock<FileArena>,
    dirty: &AtomicBool,
    fresh: FileArena,
    saved: bool,
    arm: impl FnOnce() -> T,
) -> T {
    // Watchers signal readiness before taking this lock. An event arriving
    // during startup must apply to the new arena, after its initial dirty flag.
    let mut guard = arena.write().unwrap_or_else(|e| e.into_inner());
    let watchers = arm();
    *guard = fresh;
    dirty.store(!saved, Ordering::Release);
    watchers
}

fn service_ready(status: Option<&ServiceStatusInfo>) -> bool {
    status.is_some_and(|status| status.ready)
}

fn update_service_cache(cache: &Mutex<ServiceCache>, status: Option<ServiceStatusInfo>) {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.checked_at = Some(Instant::now());
    guard.status = status;
}

fn save_snapshot_now(arena: &Arc<RwLock<FileArena>>, path: &Path, dirty: &AtomicBool) -> bool {
    let needs_compact = arena
        .read()
        .map(|guard| guard.needs_compaction())
        .unwrap_or(false);
    if needs_compact
        && let Ok(mut guard) = arena.write()
        && guard.needs_compaction()
    {
        guard.compact();
    }
    if let Ok(guard) = arena.read() {
        let saved = guard.save_snapshot(path).is_ok();
        if saved {
            dirty.store(false, Ordering::Release);
        }
        saved
    } else {
        false
    }
}

fn wait_for_wake(wake: &(Mutex<u64>, Condvar), seen_generation: &mut u64, timeout: Duration) {
    let (lock, cvar) = wake;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if *guard == *seen_generation {
        let (guard, _) = cvar
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
        *seen_generation = *guard;
    } else {
        *seen_generation = *guard;
    }
}

pub fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_manager_indexes_detects_live_create_and_persists_snapshot() {
        let base = std::env::temp_dir().join(format!("wincast_mgr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("workspace");
        let snap = base.join("file_index.bin");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs\\roadmap.md"), "# Roadmap").unwrap();

        let mgr = FileIndexManager::start_for_roots(snap.clone(), vec![root.clone()]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found = false;
        while Instant::now() < deadline {
            let (hits, _) = mgr.search("ext:md roadmap", 10, || false);
            if hits.iter().any(|h| h.name == "roadmap.md") {
                found = true;
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
        assert!(found, "initial walk should index roadmap.md");

        std::fs::write(root.join("docs\\live_added.txt"), "hello").unwrap();
        let live_deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_live = false;
        while Instant::now() < live_deadline {
            let (hits, _) = mgr.search("live_added", 10, || false);
            if hits.iter().any(|h| h.name == "live_added.txt") {
                saw_live = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(saw_live, "live watcher should index newly created file");

        mgr.shutdown();
        assert!(snap.exists(), "snapshot file should be persisted");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unready_service_keeps_local_fallback() {
        // Keep this deterministic even when the real service is installed.
        let path = std::env::temp_dir().join(format!("fallback-{}.bin", std::process::id()));
        let mut manager = FileIndexManager::start_for_roots(path.clone(), vec![]);
        manager.shutdown();
        let _ = std::fs::remove_file(path);
        manager.enable_service_probe = true;
        {
            let mut arena = manager.arena.write().unwrap();
            let root = arena.add_root(r"C:\", 0, None);
            arena.add_child(root, "cached.txt", false, 0, None);
        }
        let status = ServiceStatusInfo {
            ready: false,
            indexed_count: 0,
            volumes: vec![],
        };
        update_service_cache(&manager.service_cache, Some(status));
        assert!(manager.is_ntfs_active_cached());
        assert!(!service_ready(
            manager.cached_service_status(false).as_ref()
        ));
        let (hits, backend) = manager.search("cached", 1, || false);
        assert_eq!(hits[0].path, r"C:\cached.txt");
        assert!(matches!(backend, IndexBackendStatus::LocalReady { .. }));
    }

    #[test]
    fn event_between_watch_arm_and_arena_publish_survives() {
        let arena = Arc::new(RwLock::new(FileArena::new()));
        let dirty = Arc::new(AtomicBool::new(false));
        let mut fresh = FileArena::new();
        fresh.add_root(r"C:\", 0, None);
        let event = publish_with_watchers(&arena, &dirty, fresh, true, || {
            let arena = Arc::clone(&arena);
            let dirty = Arc::clone(&dirty);
            let (tx, rx) = std::sync::mpsc::channel();
            let thread = thread::spawn(move || {
                assert!(arena.try_write().is_err());
                tx.send(()).unwrap();
                walker::apply_watch_events(
                    "C:",
                    0,
                    &[],
                    &[(
                        windows::Win32::Storage::FileSystem::FILE_ACTION_ADDED.0,
                        "arrival.txt".into(),
                    )],
                    &arena,
                    &dirty,
                    &Arc::new(Mutex::new(Instant::now())),
                );
            });
            rx.recv().unwrap();
            thread
        });
        event.join().unwrap();
        assert!(dirty.load(Ordering::Acquire));
        assert_eq!(
            arena.read().unwrap().search("arrival", 1, || false)[0].path,
            r"C:\arrival.txt"
        );
    }
}
