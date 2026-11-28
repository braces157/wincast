pub mod arena;
pub mod ntfs_usn;
pub mod query;
pub mod service;
pub mod walker;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::indexer::arena::{FileArena, FileHit};
use crate::indexer::service::{
    ServiceStatusInfo, query_service_search, query_service_status, trigger_service_rebuild,
};
use crate::indexer::walker::{
    LiveWatcherGroup, discover_default_roots, walk_roots_parallel_with_excludes,
};

const SERVICE_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const SNAPSHOT_FLUSH_INTERVAL: Duration = Duration::from_secs(20);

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
    NtfsService { count: u64, volumes: Vec<char>, ready: bool },
    LocalIndexing { indexed_so_far: usize, cached_count: usize },
    LocalReady { count: usize, roots: Vec<String> },
}

impl IndexBackendStatus {
    pub fn short_label(&self) -> String {
        match self {
            Self::NtfsService { count, volumes, ready } => {
                let vols: String = volumes.iter().map(|c| format!("{c}:")).collect::<Vec<_>>().join(" ");
                if *ready {
                    format!("NTFS Live ({vols}) · {} items", format_count(*count))
                } else {
                    "NTFS Service scanning…".into()
                }
            }
            Self::LocalIndexing { indexed_so_far, cached_count } => {
                let shown = (*indexed_so_far).max(*cached_count);
                format!("Indexing local drives… ({} items)", format_count(shown as u64))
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
    service_cache: Mutex<(Instant, Option<ServiceStatusInfo>)>,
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
        let config = Arc::new(RwLock::new(IndexerConfig { custom_roots, extra_excludes }));
        let stop = Arc::new(AtomicBool::new(false));
        let rebuild_requested = Arc::new(AtomicBool::new(false));
        let indexing = Arc::new(AtomicBool::new(false));
        let progress_count = Arc::new(AtomicUsize::new(0));
        let dirty = Arc::new(AtomicBool::new(false));

        let arena_c = Arc::clone(&arena);
        let config_c = Arc::clone(&config);
        let snap_c = snapshot_path.clone();
        let stop_c = Arc::clone(&stop);
        let rebuild_c = Arc::clone(&rebuild_requested);
        let indexing_c = Arc::clone(&indexing);
        let progress_c = Arc::clone(&progress_count);
        let dirty_c = Arc::clone(&dirty);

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
            service_cache: Mutex::new((Instant::now() - SERVICE_PROBE_INTERVAL, None)),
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

    pub fn search<F>(&self, query: &str, limit: usize, is_cancelled: F) -> (Vec<FileHit>, IndexBackendStatus)
    where
        F: Fn() -> bool,
    {
        if let Some(svc) = self.cached_service_status(false)
            && svc.ready
            && let Some(hits) = query_service_search(query, limit)
        {
            return (
                hits,
                IndexBackendStatus::NtfsService {
                    count: svc.indexed_count,
                    volumes: svc.volumes,
                    ready: svc.ready,
                },
            );
        }

        let hits = self
            .arena
            .read()
            .map(|a| a.search(query, limit, is_cancelled))
            .unwrap_or_default();
        (hits, self.status())
    }

    pub fn status(&self) -> IndexBackendStatus {
        if let Some(svc) = self.cached_service_status(false) {
            return IndexBackendStatus::NtfsService {
                count: svc.indexed_count,
                volumes: svc.volumes,
                ready: svc.ready,
            };
        }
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
            IndexBackendStatus::LocalIndexing { indexed_so_far, cached_count } => {
                IndexStatusSummary {
                    status_text,
                    file_count: indexed_so_far.max(cached_count) as u64,
                    is_ntfs_service: false,
                    is_indexing: true,
                }
            }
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

    pub fn trigger_rebuild(&self) {
        if let Some(svc) = self.cached_service_status(true)
            && svc.ready
            && trigger_service_rebuild()
        {
            return;
        }
        self.rebuild_requested.store(true, Ordering::SeqCst);
    }

    pub fn probe_service_now(&self) -> Option<ServiceStatusInfo> {
        self.cached_service_status(true)
    }

    pub fn snapshot_path(&self) -> &PathBuf {
        &self.snapshot_path
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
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
        let Ok(mut guard) = self.service_cache.lock() else {
            return None;
        };
        if !force && guard.0.elapsed() < SERVICE_PROBE_INTERVAL {
            return guard.1.clone();
        }
        let fresh = query_service_status();
        *guard = (Instant::now(), fresh.clone());
        fresh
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
) {
    if enable_service_probe && query_service_status().is_some() {
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(2));
            if query_service_status().is_none() {
                break;
            }
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
    }

    if let Ok(mut cached) = FileArena::load_snapshot(&snapshot_path) {
        cached.rebuild_path_index();
        if let Ok(mut guard) = arena.write() {
            *guard = cached;
        }
    }

    let mut watcher: Option<LiveWatcherGroup> = None;
    let mut first_pass = true;
    let mut last_flush = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        if enable_service_probe && query_service_status().is_some() {
            if let Some(w) = watcher.take() {
                w.stop();
            }
            if let Ok(mut guard) = arena.write() {
                *guard = FileArena::new();
            }
            while !stop.load(Ordering::Relaxed) && query_service_status().is_some() {
                thread::sleep(Duration::from_secs(2));
            }
            first_pass = true;
            continue;
        }

        if first_pass || rebuild_requested.swap(false, Ordering::SeqCst) {
            first_pass = false;
            if let Some(w) = watcher.take() {
                w.stop();
            }
            let (roots, extra_excludes) = config
                .read()
                .map(|c| {
                    (
                        c.custom_roots.clone().unwrap_or_else(discover_default_roots),
                        c.extra_excludes.clone(),
                    )
                })
                .unwrap_or_else(|_| (discover_default_roots(), Vec::new()));
            indexing.store(true, Ordering::SeqCst);
            let fresh =
                walk_roots_parallel_with_excludes(&roots, &extra_excludes, &stop, &progress_count);
            if !stop.load(Ordering::Relaxed) {
                let _ = fresh.save_snapshot(&snapshot_path);
                // Hold the arena write lock while arming ReadDirectoryChangesW so no reader can
                // observe the initial walk before live watching is active (no deadlock because
                // watch_root_loop signals readiness before waiting or acquiring `arena`).
                if let Ok(mut guard) = arena.write() {
                    *guard = fresh;
                    dirty.store(false, Ordering::Relaxed);
                    last_flush = Instant::now();
                    watcher = Some(LiveWatcherGroup::start_with_excludes(
                        &roots,
                        &extra_excludes,
                        Arc::clone(&arena),
                        Arc::clone(&dirty),
                    ));
                }
            }
            indexing.store(false, Ordering::SeqCst);
        }

        if dirty.load(Ordering::Relaxed) && last_flush.elapsed() >= SNAPSHOT_FLUSH_INTERVAL {
            dirty.store(false, Ordering::Relaxed);
            if let Ok(guard) = arena.read() {
                let _ = guard.save_snapshot(&snapshot_path);
            }
            last_flush = Instant::now();
        }

        thread::sleep(Duration::from_millis(250));
    }

    if let Some(w) = watcher.take() {
        w.stop();
    }
    if dirty.load(Ordering::Relaxed)
        && let Ok(guard) = arena.read()
    {
        let _ = guard.save_snapshot(&snapshot_path);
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

        // Live file creation detected by ReadDirectoryChangesW without rebuild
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
}
