use super::{SharedRuntime, UiState, maybe_refresh_clipboard_view, show_toast};
use crate::AppWindow;
use crate::core::cleanup_files;
use crate::core::storage::Storage;
use crate::platform::message_loop::LoopCommand;
use slint::{TimerMode, Weak};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClipboardCapture {
    Disabled,
    Capturing,
    PausedUntil(Instant),
}

impl ClipboardCapture {
    fn configure(self, enabled: bool) -> Self {
        match (enabled, self) {
            (false, _) => Self::Disabled,
            (true, Self::Disabled) => Self::Capturing,
            (true, state) => state,
        }
    }
}

pub struct ClipboardRuntime {
    pub(super) tx: mpsc::SyncSender<(u64, ClipboardPersistJob)>,
    pub(super) clipboard_clear_epoch: Arc<AtomicU64>,
    pub(super) capture: Mutex<ClipboardCapture>,
}

impl SharedRuntime {
    fn update_capture(
        &self,
        change: impl FnOnce(ClipboardCapture) -> ClipboardCapture,
    ) -> ClipboardCapture {
        let next = {
            let mut state = self
                .clip_tx
                .capture
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let next = change(*state);
            if *state == next {
                return next;
            }
            *state = next;
            next
        };
        if let Some(h) = self
            .msg_loop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            h.send(LoopCommand::SetClipboardPaused(
                next != ClipboardCapture::Capturing,
            ));
        }
        next
    }

    pub(crate) fn configure_clipboard_capture(&self, enabled: bool) {
        self.update_capture(|state| state.configure(enabled));
    }
}

impl ClipboardRuntime {
    pub fn clear_epoch(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.clipboard_clear_epoch)
    }

    pub(super) fn enqueue_at_epoch(&self, capture_epoch: u64, job: ClipboardPersistJob) {
        if *self.capture.lock().unwrap_or_else(|e| e.into_inner()) == ClipboardCapture::Capturing
            && capture_epoch == self.clipboard_clear_epoch.load(Ordering::Acquire)
        {
            let _ = self.tx.try_send((capture_epoch, job));
        }
    }

    #[cfg(test)]
    pub(super) fn enqueue(&self, job: ClipboardPersistJob) {
        let epoch = self.clipboard_clear_epoch.load(Ordering::Acquire);
        self.enqueue_at_epoch(epoch, job);
    }

    pub(crate) fn clear(&self, storage: &Mutex<Storage>, keep_pins: bool) -> anyhow::Result<()> {
        let (epoch, removed) = {
            let guard = storage.lock().unwrap_or_else(|e| e.into_inner());
            let removed = if keep_pins {
                guard.clear_unpinned_clipboard()?
            } else {
                guard.clear_clipboard_history()?
            };
            // Serialize the cutoff with the worker's final check and upsert.
            (
                self.clipboard_clear_epoch.fetch_add(1, Ordering::AcqRel) + 1,
                removed,
            )
        };
        crate::providers::smart_paste::clear_translation_cache();
        let cleanup = (epoch, ClipboardPersistJob::CleanupAndVacuum(removed));
        if let Err(
            mpsc::TrySendError::Full((_, ClipboardPersistJob::CleanupAndVacuum(paths)))
            | mpsc::TrySendError::Disconnected((_, ClipboardPersistJob::CleanupAndVacuum(paths))),
        ) = self.tx.try_send(cleanup)
        {
            cleanup_and_vacuum(storage, &paths);
        }
        Ok(())
    }
}

fn cleanup_and_vacuum(storage: &Mutex<Storage>, paths: &[String]) {
    cleanup_files(paths);
    let _ = storage
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reclaim_space();
}

pub enum ClipboardPersistJob {
    Text {
        text: String,
        source_app: Option<String>,
        limit: usize,
    },
    Image {
        hash: String,
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
        source_app: Option<String>,
        limit: usize,
        max_image_mb: u32,
    },
    Files {
        hash: String,
        paths: Vec<PathBuf>,
        source_app: Option<String>,
        limit: usize,
    },
    CleanupAndVacuum(Vec<String>),
}

pub fn spawn_clipboard_persist_worker(
    storage: Arc<Mutex<Storage>>,
    data_dir: PathBuf,
) -> ClipboardRuntime {
    let (tx, rx) = mpsc::sync_channel(32);
    let clipboard_clear_epoch = Arc::new(AtomicU64::new(0));
    let worker_epoch = clipboard_clear_epoch.clone();
    let _ = std::thread::Builder::new()
        .name("wincast-clip-persist".to_string())
        .spawn(move || {
            let mut tmp_seq = 0;
            for (epoch, job) in rx {
                if persist_job(&storage, &data_dir, &worker_epoch, epoch, job, &mut tmp_seq) {
                    let _ = slint::invoke_from_event_loop(|| {
                        crate::with_ui_ctx(|rt, ui, weak| {
                            if let Some(win) = weak.upgrade() {
                                maybe_refresh_clipboard_view(rt, ui, &win);
                            }
                        });
                    });
                }
            }
        });
    ClipboardRuntime {
        tx,
        clipboard_clear_epoch,
        capture: Mutex::new(ClipboardCapture::Capturing),
    }
}

pub(super) fn persist_job(
    storage: &Mutex<Storage>,
    data_dir: &std::path::Path,
    current: &AtomicU64,
    epoch: u64,
    job: ClipboardPersistJob,
    tmp_seq: &mut u64,
) -> bool {
    let current_storage = || {
        let guard = storage.lock().unwrap_or_else(|e| e.into_inner());
        (epoch == current.load(Ordering::Acquire)).then_some(guard)
    };
    let saved = match job {
        ClipboardPersistJob::Text {
            text,
            source_app,
            limit,
        } => {
            let Some(guard) = current_storage() else {
                return false;
            };
            guard.upsert_clipboard_text_with_source(&text, source_app.as_deref(), limit)
        }
        ClipboardPersistJob::Files {
            hash,
            paths,
            source_app,
            limit,
        } => {
            let Some(guard) = current_storage() else {
                return false;
            };
            guard.upsert_clipboard_files_with_source(&hash, &paths, source_app.as_deref(), limit)
        }
        ClipboardPersistJob::Image {
            hash,
            png_bytes,
            width,
            height,
            source_app,
            limit,
            max_image_mb,
        } => {
            if epoch != current.load(Ordering::Acquire) {
                return false;
            }
            let dir = data_dir.join("clipboard");
            if std::fs::create_dir_all(&dir).is_err() {
                return false;
            }
            let path = dir.join(format!("{hash}.png"));
            // Keep slow writes off the storage lock. Only publish a current capture.
            let tmp = if path.exists() {
                None
            } else {
                *tmp_seq = tmp_seq.wrapping_add(1);
                let tmp = dir.join(format!("{hash}.{}.{tmp_seq}.tmp", std::process::id()));
                if std::fs::write(&tmp, png_bytes).is_err() {
                    let _ = std::fs::remove_file(tmp);
                    return false;
                }
                Some(tmp)
            };
            let Some(guard) = current_storage() else {
                if let Some(tmp) = tmp {
                    let _ = std::fs::remove_file(tmp);
                }
                return false;
            };
            let created = if let Some(tmp) = tmp {
                if std::fs::rename(&tmp, &path).is_ok() {
                    true
                } else {
                    let _ = std::fs::remove_file(tmp);
                    if !path.exists() {
                        return false;
                    }
                    false
                }
            } else {
                false
            };
            let result = guard.upsert_clipboard_image_with_source(
                &hash,
                &path.to_string_lossy(),
                &format!("Image {width}x{height}"),
                source_app.as_deref(),
                limit,
            );
            if result.is_ok() {
                let budget = u64::from(max_image_mb) * 1024 * 1024;
                let pruned = guard
                    .prune_clipboard_images_to_budget(budget)
                    .unwrap_or_default();
                drop(guard);
                cleanup_files(&pruned);
            } else if created {
                let _ = std::fs::remove_file(path);
            }
            result
        }
        // Cleanup is owed even when another clear has since advanced the epoch.
        ClipboardPersistJob::CleanupAndVacuum(paths) => {
            cleanup_and_vacuum(storage, &paths);
            return false;
        }
    };
    if let Ok((_, pruned)) = saved {
        cleanup_files(&pruned);
        true
    } else {
        false
    }
}

pub(super) fn set_clipboard_pause(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    weak: &Weak<AppWindow>,
    win: &AppWindow,
    minutes: u32,
) {
    ui.borrow().clipboard_resume_timer.stop();
    let duration = Duration::from_secs(u64::from(minutes) * 60);
    let deadline = Instant::now() + duration;
    let state = rt.update_capture(|state| match (state, minutes) {
        (ClipboardCapture::Disabled, _) => ClipboardCapture::Disabled,
        (_, 0) => ClipboardCapture::Capturing,
        _ => ClipboardCapture::PausedUntil(deadline),
    });
    match state {
        ClipboardCapture::Disabled => {
            show_toast(ui, weak, win, "Clipboard history is disabled", true)
        }
        ClipboardCapture::Capturing => {
            show_toast(ui, weak, win, "Clipboard history resumed", false)
        }
        ClipboardCapture::PausedUntil(_) => {
            let runtime = Arc::downgrade(rt);
            ui.borrow()
                .clipboard_resume_timer
                .start(TimerMode::SingleShot, duration, move || {
                    let Some(rt) = runtime.upgrade() else { return };
                    let mut resumed = false;
                    rt.update_capture(|current| {
                        if current == ClipboardCapture::PausedUntil(deadline) {
                            resumed = true;
                            ClipboardCapture::Capturing
                        } else {
                            current
                        }
                    });
                    if resumed {
                        crate::with_ui_ctx(|_, ui, weak| {
                            if let Some(win) = weak.upgrade() {
                                show_toast(ui, weak, &win, "Clipboard history resumed", false);
                            }
                        });
                    }
                });
            show_toast(
                ui,
                weak,
                win,
                &format!("Clipboard history paused for {minutes}m"),
                false,
            );
        }
    }
}
