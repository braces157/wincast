use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};

use crate::core::types::ActionItem;
use crate::extensions::protocol::{
    ExtensionView, RpcRequest, RpcResponse, decode_ndjson_line, encode_ndjson_line,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_STDOUT_LINE_BYTES: usize = 1024 * 1024;
const STDOUT_CHANNEL_CAPACITY: usize = 64;
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct ExtensionSpec {
    pub id: String,
    pub title: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

enum WorkerOutput {
    Line(String),
    LineTooLong,
    Eof,
}

struct WorkerProcess {
    child: Child,
    requests: mpsc::SyncSender<String>,
    written: Receiver<std::io::Result<()>>,
    lines_rx: Receiver<WorkerOutput>,
}

impl WorkerProcess {
    fn spawn(spec: &ExtensionSpec) -> Result<Self> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn extension {}", spec.id))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("missing stdin pipe for {}", spec.id))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("missing stdout pipe for {}", spec.id))?;
        // A worker may stop consuming stdin. Keep blocking pipe writes off
        // the calling thread so the same deadline covers both directions.
        let (requests, incoming) = mpsc::sync_channel::<String>(1);
        let (ack, written) = mpsc::sync_channel(1);
        thread::spawn(move || {
            while let Ok(payload) = incoming.recv() {
                let result = stdin
                    .write_all(payload.as_bytes())
                    .and_then(|_| stdin.flush());
                if ack.send(result).is_err() {
                    break;
                }
            }
        });
        let (tx, rx) = mpsc::sync_channel(STDOUT_CHANNEL_CAPACITY);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_line(&mut reader, MAX_STDOUT_LINE_BYTES) {
                    Ok(BoundedLine::Line(text)) => {
                        if tx.send(WorkerOutput::Line(text)).is_err() {
                            break;
                        }
                    }
                    Ok(BoundedLine::TooLong) => {
                        if tx.send(WorkerOutput::LineTooLong).is_err() {
                            break;
                        }
                    }
                    Ok(BoundedLine::Eof) | Err(_) => break,
                }
            }
            let _ = tx.send(WorkerOutput::Eof);
        });
        Ok(Self {
            child,
            requests,
            written,
            lines_rx: rx,
        })
    }

    fn terminate(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum BoundedLine {
    Line(String),
    TooLong,
    Eof,
}

fn read_bounded_line(reader: &mut impl BufRead, max_bytes: usize) -> std::io::Result<BoundedLine> {
    let mut buf: Vec<u8> = Vec::new();
    let mut saw_data = false;
    let mut too_long = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if !saw_data {
                return Ok(BoundedLine::Eof);
            }
            break;
        }
        saw_data = true;
        let newline = available.iter().position(|&b| b == b'\n');
        let content_len = newline.unwrap_or(available.len());
        if !too_long {
            if buf.len() + content_len > max_bytes {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&available[..content_len]);
            }
        }
        let consumed = newline.map_or(available.len(), |pos| pos + 1);
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }
    if too_long {
        return Ok(BoundedLine::TooLong);
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(BoundedLine::Line(
        String::from_utf8_lossy(&buf).into_owned(),
    ))
}

type Worker = Arc<Mutex<WorkerProcess>>;

// Open/close and removal share the registry lock. No pipe I/O or process
// termination runs while this lock is held.
struct WorkerSlot {
    process: Worker,
    view_closed_at: Option<Instant>,
}

pub struct ExtensionHost {
    specs: Mutex<HashMap<String, ExtensionSpec>>,
    workers: Mutex<HashMap<String, WorkerSlot>>,
    next_id: AtomicU64,
    read_timeout: Duration,
    idle_timeout: Duration,
}

impl Default for ExtensionHost {
    fn default() -> Self {
        Self::new(DEFAULT_READ_TIMEOUT, DEFAULT_IDLE_TIMEOUT)
    }
}

impl ExtensionHost {
    pub fn new(read_timeout: Duration, idle_timeout: Duration) -> Self {
        Self {
            specs: Mutex::new(HashMap::new()),
            workers: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            read_timeout,
            idle_timeout,
        }
    }

    pub fn register(&self, spec: ExtensionSpec) {
        if let Ok(mut specs) = self.specs.lock() {
            specs.insert(spec.id.clone(), spec);
        }
    }

    pub fn list_specs(&self) -> Vec<ExtensionSpec> {
        self.specs
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn call(&self, ext_id: &str, method: &str, params: serde_json::Value) -> ExtensionView {
        let spec = match self.specs.lock().ok().and_then(|m| m.get(ext_id).cloned()) {
            Some(s) => s,
            None => return error_view(ext_id, "Extension is not registered."),
        };
        let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest::new(req_id, method, params);
        let payload = match encode_ndjson_line(&req) {
            Ok(p) => p,
            Err(e) => return error_view(&spec.title, &format!("Failed to encode request: {e}")),
        };
        let worker = match self.worker_for(&spec) {
            Ok(worker) => worker,
            Err(err) => return error_view(&spec.title, &err.to_string()),
        };
        let result = worker
            .lock()
            .map_err(|_| anyhow!("extension worker lock poisoned"))
            .and_then(|mut process| self.exchange(&mut process, &spec, req_id, payload));
        match result {
            Ok(view) => view,
            Err(err) => {
                self.discard_failed_worker(ext_id, &worker);
                error_view(&spec.title, &err.to_string())
            }
        }
    }

    fn exchange(
        &self,
        worker: &mut WorkerProcess,
        spec: &ExtensionSpec,
        req_id: u64,
        payload: String,
    ) -> Result<ExtensionView> {
        if let Ok(Some(status)) = worker.child.try_wait() {
            return Err(anyhow!("Extension exited early ({status})"));
        }
        let started = Instant::now();
        let remaining = || self.read_timeout.saturating_sub(started.elapsed());
        let timeout = || {
            anyhow!(
                "Extension timed out after {}ms",
                self.read_timeout.as_millis()
            )
        };
        worker
            .requests
            .try_send(payload)
            .map_err(|_| anyhow!("Extension stdin unavailable"))?;
        worker
            .written
            .recv_timeout(remaining())
            .map_err(|err| match err {
                RecvTimeoutError::Timeout => timeout(),
                RecvTimeoutError::Disconnected => anyhow!("Extension stdin disconnected"),
            })?
            .context("Failed writing JSON-RPC request to extension")?;

        let raw_line = match worker.lines_rx.recv_timeout(remaining()) {
            Ok(WorkerOutput::Line(line)) => line,
            Ok(WorkerOutput::LineTooLong) => {
                return Err(anyhow!(
                    "Extension response exceeded {} KiB limit",
                    MAX_STDOUT_LINE_BYTES / 1024
                ));
            }
            Ok(WorkerOutput::Eof) => {
                let code = worker
                    .child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "EOF".into());
                return Err(anyhow!("Extension crashed or closed stdout ({code})"));
            }
            Err(RecvTimeoutError::Timeout) => return Err(timeout()),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(anyhow!("Extension stdout channel disconnected"));
            }
        };

        let resp: RpcResponse = decode_ndjson_line(&raw_line)
            .with_context(|| format!("Invalid JSON-RPC response from {}", spec.id))?;
        resp.validate(req_id)?
            .map_err(|err| anyhow!("Extension error ({}): {}", err.code, err.message))
    }

    fn worker_for(&self, spec: &ExtensionSpec) -> Result<Worker> {
        let mut workers = self
            .workers
            .lock()
            .map_err(|_| anyhow!("extension host lock poisoned"))?;
        if let Some(slot) = workers.get_mut(&spec.id) {
            slot.view_closed_at = None;
            return Ok(Arc::clone(&slot.process));
        }
        let process = Arc::new(Mutex::new(WorkerProcess::spawn(spec)?));
        workers.insert(
            spec.id.clone(),
            WorkerSlot {
                process: Arc::clone(&process),
                view_closed_at: None,
            },
        );
        Ok(process)
    }

    fn discard_failed_worker(&self, id: &str, failed: &Worker) {
        let removed = self.workers.lock().ok().and_then(|mut workers| {
            if workers
                .get(id)
                .is_some_and(|slot| Arc::ptr_eq(&slot.process, failed))
            {
                workers.remove(id)
            } else {
                None
            }
        });
        if let Some(slot) = removed {
            slot.terminate();
        }
    }

    pub fn mark_view_opened(&self, ext_id: &str) {
        if let Ok(mut workers) = self.workers.lock()
            && let Some(slot) = workers.get_mut(ext_id)
        {
            slot.view_closed_at = None;
        }
    }

    pub fn mark_view_closed(&self, ext_id: &str) {
        self.mark_view_closed_at(ext_id, Instant::now());
    }

    pub fn mark_view_closed_at(&self, ext_id: &str, closed_at: Instant) {
        if let Ok(mut workers) = self.workers.lock()
            && let Some(slot) = workers.get_mut(ext_id)
        {
            slot.view_closed_at = Some(closed_at);
        }
    }

    pub fn reap_idle(&self) -> Vec<String> {
        self.reap_idle_at(Instant::now())
    }

    pub fn reap_idle_at(&self, now: Instant) -> Vec<String> {
        let expired: Vec<_> = match self.workers.lock() {
            Ok(mut workers) => workers
                .extract_if(|_, slot| {
                    // Calls hold an Arc from lookup until their exchange completes.
                    Arc::strong_count(&slot.process) == 1
                        && slot.view_closed_at.is_some_and(|closed_at| {
                            now.saturating_duration_since(closed_at) >= self.idle_timeout
                        })
                })
                .collect(),
            Err(_) => return Vec::new(),
        };
        expired
            .into_iter()
            .map(|(id, slot)| {
                slot.terminate();
                id
            })
            .collect()
    }

    pub fn active_worker_count(&self) -> usize {
        self.workers.lock().map(|w| w.len()).unwrap_or(0)
    }

    pub fn kill_worker(&self, ext_id: &str) {
        let worker = self
            .workers
            .lock()
            .ok()
            .and_then(|mut workers| workers.remove(ext_id));
        if let Some(slot) = worker {
            slot.terminate();
        }
    }

    pub fn shutdown_all(&self) {
        let workers = self
            .workers
            .lock()
            .map(|mut workers| std::mem::take(&mut *workers))
            .unwrap_or_default();
        for slot in workers.into_values() {
            slot.terminate();
        }
    }
}

impl WorkerSlot {
    fn terminate(self) {
        self.process
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .terminate();
    }
}

impl Drop for ExtensionHost {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

pub fn error_view(title: &str, message: &str) -> ExtensionView {
    ExtensionView::Detail {
        title: format!("{title} — Error"),
        markdown: format!(
            "## Extension unavailable\n\n{message}\n\nPress **Enter** to restart the extension."
        ),
        actions: vec![ActionItem::new("restart", "Restart Extension", "Enter")],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd_spec(id: &str, command_line: &str) -> ExtensionSpec {
        ExtensionSpec {
            id: id.into(),
            title: format!("Test {id}"),
            program: PathBuf::from("cmd.exe"),
            args: vec!["/C".into(), command_line.into()],
            cwd: None,
        }
    }

    #[test]
    fn oversized_line_is_drained_before_next_response() {
        let mut input = BufReader::with_capacity(2, &b"12345\nok\r\n"[..]);
        assert!(matches!(
            read_bounded_line(&mut input, 4).unwrap(),
            BoundedLine::TooLong
        ));
        assert!(
            matches!(read_bounded_line(&mut input, 4).unwrap(), BoundedLine::Line(s) if s == "ok")
        );
        assert!(matches!(
            read_bounded_line(&mut input, 4).unwrap(),
            BoundedLine::Eof
        ));
    }

    #[test]
    fn stale_failure_cannot_kill_replacement() {
        let host = ExtensionHost::default();
        let spec = cmd_spec("worker", "set /p input=");
        let failed = host.worker_for(&spec).unwrap();
        host.kill_worker(&spec.id);
        let replacement = host.worker_for(&spec).unwrap();
        host.discard_failed_worker(&spec.id, &failed);
        assert!(Arc::ptr_eq(&replacement, &host.worker_for(&spec).unwrap()));
        host.discard_failed_worker(&spec.id, &replacement);
        assert_eq!(host.active_worker_count(), 0);
    }

    #[test]
    fn reopened_worker_survives_reap() {
        let host = ExtensionHost::default();
        let spec = cmd_spec("worker", "set /p input=");
        let active = host.worker_for(&spec).unwrap();
        let closed = Instant::now();
        let expired = closed + DEFAULT_IDLE_TIMEOUT;
        host.mark_view_closed_at(&spec.id, closed);
        assert!(host.reap_idle_at(expired).is_empty());
        drop(active);
        host.mark_view_opened(&spec.id);
        assert!(host.reap_idle_at(expired).is_empty());
        assert_eq!(host.active_worker_count(), 1);
        host.mark_view_closed_at(&spec.id, expired);
        assert_eq!(host.reap_idle_at(expired + DEFAULT_IDLE_TIMEOUT), [spec.id]);
    }

    #[test]
    fn blocked_stdin_obeys_exchange_timeout() {
        let host = ExtensionHost::new(Duration::from_millis(200), DEFAULT_IDLE_TIMEOUT);
        host.register(ExtensionSpec {
            id: "blocked".into(),
            title: "Blocked".into(),
            program: "powershell.exe".into(),
            args: vec![
                "-NoProfile".into(),
                "-Command".into(),
                "Start-Sleep -Seconds 15".into(),
            ],
            cwd: None,
        });
        let started = Instant::now();
        let view = host.call(
            "blocked",
            "query",
            serde_json::Value::String("x".repeat(1024 * 1024)),
        );
        assert!(
            matches!(view, ExtensionView::Detail { ref markdown, .. } if markdown.contains("timed out"))
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(host.active_worker_count(), 0);
    }

    #[test]
    fn handles_invalid_json_and_crash_cleanly() {
        let host = ExtensionHost::new(Duration::from_secs(5), DEFAULT_IDLE_TIMEOUT);
        host.register(cmd_spec("bad-json", "echo {not-valid-json"));
        let view = host.call("bad-json", "query", serde_json::json!({}));
        match view {
            ExtensionView::Detail { title, actions, .. } => {
                assert!(title.contains("Error"));
                assert_eq!(actions[0].id, "restart");
            }
            other => panic!("expected error Detail view, got {other:?}"),
        }
        assert_eq!(host.active_worker_count(), 0);

        host.register(cmd_spec("crash", "exit /b 42"));
        let view2 = host.call("crash", "query", serde_json::json!({}));
        assert!(matches!(view2, ExtensionView::Detail { .. }));
        assert_eq!(host.active_worker_count(), 0);
    }

    #[test]
    fn reaps_idle_workers_after_60s_bookkeeping() {
        let host = ExtensionHost::new(Duration::from_secs(10), Duration::from_secs(60));
        let spec = ExtensionSpec {
            id: "idle-ext".into(),
            title: "Idle Ext".into(),
            program: PathBuf::from("powershell.exe"),
            args: vec![
                "-NoProfile".into(),
                "-Command".into(),
                r#"$line = [Console]::In.ReadLine(); Write-Output '{"id":1,"result":{"type":"list","title":"OK","items":[]}}'; Start-Sleep -Seconds 30"#.into(),
            ],
            cwd: None,
        };
        host.register(spec);
        let view = host.call("idle-ext", "query", serde_json::json!({}));
        assert!(matches!(view, ExtensionView::List { ref title, .. } if title == "OK"));
        assert_eq!(host.active_worker_count(), 1);

        let t0 = Instant::now();
        assert!(host.reap_idle_at(t0 + Duration::from_secs(120)).is_empty());

        host.mark_view_closed_at("idle-ext", t0);
        assert!(host.reap_idle_at(t0 + Duration::from_secs(59)).is_empty());
        assert_eq!(host.active_worker_count(), 1);

        let reaped = host.reap_idle_at(t0 + Duration::from_secs(60));
        assert_eq!(reaped, vec!["idle-ext".to_string()]);
        assert_eq!(host.active_worker_count(), 0);
    }
}
