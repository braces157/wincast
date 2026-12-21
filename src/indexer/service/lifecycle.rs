use super::codec::encode_status_response;
use crate::indexer::arena::{FileArena, VolumeCursor};
use crate::indexer::ntfs_usn::{scan_all_ntfs_volumes, watch_with_rebuild_callback};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;
use windows::Win32::System::Memory::{GetProcessHeap, HEAP_FLAGS, HeapCompact};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;

#[derive(Default)]
pub(super) enum ServicePhase {
    #[default]
    Scanning,
    Ready(Vec<char>),
    RebuildRequested,
    Failed,
}

#[derive(Default)]
pub(super) struct ServiceShared {
    pub(super) arena: Arc<RwLock<FileArena>>,
    pub(super) phase: RwLock<ServicePhase>,
}

impl ServiceShared {
    pub(super) fn request_rebuild(&self) {
        let mut phase = self.phase.write().unwrap_or_else(|e| e.into_inner());
        if matches!(*phase, ServicePhase::Ready(_) | ServicePhase::Failed) {
            *phase = ServicePhase::RebuildRequested;
        }
    }

    fn ready(&self) -> bool {
        self.phase
            .read()
            .is_ok_and(|p| matches!(*p, ServicePhase::Ready(_)))
    }

    pub(super) fn status_response(&self) -> Vec<u8> {
        if let Ok(phase) = self.phase.read()
            && let ServicePhase::Ready(volumes) = &*phase
            && let Ok(arena) = self.arena.read()
        {
            return encode_status_response(true, arena.alive_count() as u64, volumes);
        }
        encode_status_response(false, 0, &[])
    }

    pub(super) fn rescan(
        &self,
        scan: impl FnOnce() -> Result<(FileArena, Vec<char>)>,
    ) -> Result<Vec<VolumeCursor>> {
        *self.phase.write().unwrap_or_else(|e| e.into_inner()) = ServicePhase::Scanning;
        // Drop the previous arena before allocating a replacement.
        *self.arena.write().unwrap_or_else(|e| e.into_inner()) = FileArena::new();
        match scan() {
            Ok((arena, volumes)) => {
                let cursors = arena.cursors.clone();
                *self.arena.write().unwrap_or_else(|e| e.into_inner()) = arena;
                *self.phase.write().unwrap_or_else(|e| e.into_inner()) =
                    ServicePhase::Ready(volumes);
                Ok(cursors)
            }
            Err(err) => {
                *self.phase.write().unwrap_or_else(|e| e.into_inner()) = ServicePhase::Failed;
                Err(err)
            }
        }
    }
}

pub(super) fn ntfs_indexer_lifecycle(shared: Arc<ServiceShared>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        let cursors = match shared.rescan(|| scan_all_ntfs_volumes(&stop)) {
            Ok(cursors) => cursors,
            Err(_) => {
                for _ in 0..20 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
        };
        // SAFETY: Compacting our own process heap and trimming the working set releases
        // temporary scan pages back to Windows.
        unsafe {
            if let Ok(heap) = GetProcessHeap() {
                let _ = HeapCompact(heap, HEAP_FLAGS(0));
            }
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }

        let watch_stop = Arc::new(AtomicBool::new(false));
        let watchers = watch_with_rebuild_callback(
            cursors,
            Arc::clone(&shared.arena),
            Arc::clone(&watch_stop),
            {
                let shared = Arc::clone(&shared);
                Arc::new(move || shared.request_rebuild())
            },
        );
        while !stop.load(Ordering::Relaxed) && shared.ready() {
            thread::sleep(Duration::from_millis(200));
        }
        watch_stop.store(true, Ordering::SeqCst);
        for w in watchers {
            let _ = w.join();
        }
    }
}
