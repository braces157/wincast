use super::{PlatformEvent, wake_loop};
use crate::platform::icons::dib_to_png;
use anyhow::Result;
use std::os::windows::io::OwnedHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

pub(super) enum ClipboardImageJob {
    Png {
        bytes: Vec<u8>,
        source_app: Option<String>,
        capture_epoch: u64,
    },
    Dib {
        bytes: Vec<u8>,
        source_app: Option<String>,
        capture_epoch: u64,
    },
}

impl ClipboardImageJob {
    fn capture_epoch(&self) -> u64 {
        match self {
            Self::Png { capture_epoch, .. } | Self::Dib { capture_epoch, .. } => *capture_epoch,
        }
    }
}

#[derive(Default)]
pub(super) struct ImageEncodeQueue {
    pub(super) pending: Option<(u32, ClipboardImageJob)>,
    pub(super) completed: Option<PlatformEvent>,
    pub(super) latest_seq: u32,
    pub(super) next_seq: u32,
    pub(super) shutdown: bool,
}

pub(super) struct ImageEncoder {
    pub(super) queue: Arc<(Mutex<ImageEncodeQueue>, Condvar)>,
    pub(super) join: Option<std::thread::JoinHandle<()>>,
}

impl ImageEncoder {
    pub(super) fn spawn(wake: Arc<OwnedHandle>, clear_epoch: Arc<AtomicU64>) -> Result<Self> {
        let queue = Arc::new((Mutex::new(ImageEncodeQueue::default()), Condvar::new()));
        let thread_queue = Arc::clone(&queue);
        let join = std::thread::Builder::new()
            .name("wincast-clip-image".into())
            .spawn(move || run_image_encoder(thread_queue, wake, clear_epoch))?;
        Ok(Self {
            queue,
            join: Some(join),
        })
    }

    pub(super) fn submit(&self, job: ClipboardImageJob) {
        let (lock, cvar) = &*self.queue;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        if queue.shutdown {
            return;
        }
        queue.next_seq = queue.next_seq.wrapping_add(1);
        if queue.next_seq == 0 {
            queue.next_seq = 1;
        }
        let seq = queue.next_seq;
        queue.latest_seq = seq;
        queue.completed = None;
        queue.pending = Some((seq, job));
        drop(queue);
        cvar.notify_one();
    }

    pub(super) fn cancel(&self) {
        let mut queue = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        queue.latest_seq = 0;
        queue.pending = None;
        queue.completed = None;
    }

    pub(super) fn take_completed(&self) -> Option<PlatformEvent> {
        self.queue
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .completed
            .take()
    }

    pub(super) fn shutdown(&mut self) {
        let (lock, cvar) = &*self.queue;
        {
            let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
            queue.shutdown = true;
            queue.completed = None;
            queue.pending = None;
        }
        cvar.notify_all();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for ImageEncoder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_image_encoder(
    queue: Arc<(Mutex<ImageEncodeQueue>, Condvar)>,
    wake: Arc<OwnedHandle>,
    clear_epoch: Arc<AtomicU64>,
) {
    let (lock, cvar) = &*queue;
    loop {
        let (seq, job) = {
            let mut queue_guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if queue_guard.shutdown {
                    return;
                }
                if let Some(job) = queue_guard.pending.take() {
                    break job;
                }
                queue_guard = cvar.wait(queue_guard).unwrap_or_else(|e| e.into_inner());
            }
        };
        let capture_epoch = job.capture_epoch();
        if !image_job_is_current(&queue, seq)
            || capture_epoch != clear_epoch.load(Ordering::Acquire)
        {
            continue;
        }
        let Some(event) = encode_clipboard_image(job) else {
            continue;
        };
        if capture_epoch != clear_epoch.load(Ordering::Acquire) {
            continue;
        }
        if complete_image(&queue, seq, event) {
            wake_loop(&wake);
        }
    }
}

pub(super) fn complete_image(
    queue: &Arc<(Mutex<ImageEncodeQueue>, Condvar)>,
    seq: u32,
    event: PlatformEvent,
) -> bool {
    let mut queue = queue.0.lock().unwrap_or_else(|e| e.into_inner());
    if queue.shutdown || queue.latest_seq != seq {
        return false;
    }
    queue.completed = Some(event);
    true
}

pub(super) fn image_job_is_current(
    queue: &Arc<(Mutex<ImageEncodeQueue>, Condvar)>,
    seq: u32,
) -> bool {
    let (lock, _) = &**queue;
    let queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    !queue.shutdown && queue.latest_seq == seq
}

fn encode_clipboard_image(job: ClipboardImageJob) -> Option<PlatformEvent> {
    let (png_bytes, width, height, source_app, capture_epoch) = match job {
        ClipboardImageJob::Png {
            bytes,
            source_app,
            capture_epoch,
        } => {
            let (width, height) = probe_png_dimensions(&bytes)?;
            (bytes, width, height, source_app, capture_epoch)
        }
        ClipboardImageJob::Dib {
            bytes,
            source_app,
            capture_epoch,
        } => {
            let (png, width, height) = dib_to_png(&bytes)?;
            (png, width, height, source_app, capture_epoch)
        }
    };
    let hash = blake3::hash(&png_bytes).to_hex().to_string();
    Some(PlatformEvent::ClipboardImage {
        hash,
        png_bytes,
        width,
        height,
        source_app,
        capture_epoch,
    })
}

fn probe_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let reader = png::Decoder::new(bytes).read_info().ok()?;
    Some((reader.info().width, reader.info().height))
}
