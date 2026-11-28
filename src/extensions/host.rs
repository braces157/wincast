use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};

use crate::core::types::ActionItem;
use crate::extensions::protocol::{
    ExtensionView, RpcRequest, RpcResponse, decode_ndjson_line, encode_ndjson_line,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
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

struct WorkerProcess {
    child: Child,
    stdin: ChildStdin,
    lines_rx: Receiver<Option<String>>,
    view_closed_at: Option<Instant>,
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
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("missing stdin pipe for {}", spec.id))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("missing stdout pipe for {}", spec.id))?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(text) => {
                        if tx.send(Some(text)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(None);
        });
        Ok(Self {
            child,
            stdin,
            lines_rx: rx,
            view_closed_at: None,
        })
    }

    fn terminate(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct ExtensionHost {
    specs: Mutex<HashMap<String, ExtensionSpec>>,
    workers: Mutex<HashMap<String, WorkerProcess>>,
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

    pub fn call(
        &self,
        ext_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> ExtensionView {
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
        match self.exchange(&spec, req_id, &payload) {
            Ok(view) => view,
            Err(err) => {
                self.kill_worker(ext_id);
                error_view(&spec.title, &err.to_string())
            }
        }
    }

    fn exchange(&self, spec: &ExtensionSpec, req_id: u64, payload: &str) -> Result<ExtensionView> {
        let mut workers = self
            .workers
            .lock()
            .map_err(|_| anyhow!("extension host lock poisoned"))?;
        if !workers.contains_key(&spec.id) {
            workers.insert(spec.id.clone(), WorkerProcess::spawn(spec)?);
        }
        let worker = workers
            .get_mut(&spec.id)
            .ok_or_else(|| anyhow!("missing worker {}", spec.id))?;
        worker.view_closed_at = None;
        if let Ok(Some(status)) = worker.child.try_wait() {
            return Err(anyhow!("Extension exited early ({status})"));
        }
        worker
            .stdin
            .write_all(payload.as_bytes())
            .and_then(|_| worker.stdin.flush())
            .context("Failed writing JSON-RPC request to extension")?;

        let raw_line = match worker.lines_rx.recv_timeout(self.read_timeout) {
            Ok(Some(line)) => line,
            Ok(None) => {
                let code = worker
                    .child
                    .try_wait()
                    .ok()
                    .flatten()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "EOF".into());
                return Err(anyhow!("Extension crashed or closed stdout ({code})"));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(anyhow!(
                    "Extension timed out after {}ms",
                    self.read_timeout.as_millis()
                ));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(anyhow!("Extension stdout channel disconnected"));
            }
        };

        let resp: RpcResponse = decode_ndjson_line(&raw_line)
            .with_context(|| format!("Invalid JSON-RPC response from {}", spec.id))?;
        if resp.id != req_id {
            return Err(anyhow!(
                "Mismatched JSON-RPC id (expected {req_id}, got {})",
                resp.id
            ));
        }
        if let Some(err) = resp.error {
            return Err(anyhow!("Extension error ({}): {}", err.code, err.message));
        }
        resp.result
            .ok_or_else(|| anyhow!("Extension response omitted both result and error"))
    }

    pub fn mark_view_opened(&self, ext_id: &str) {
        if let Ok(mut workers) = self.workers.lock()
            && let Some(w) = workers.get_mut(ext_id)
        {
            w.view_closed_at = None;
        }
    }

    pub fn mark_view_closed(&self, ext_id: &str) {
        self.mark_view_closed_at(ext_id, Instant::now());
    }

    pub fn mark_view_closed_at(&self, ext_id: &str, closed_at: Instant) {
        if let Ok(mut workers) = self.workers.lock()
            && let Some(w) = workers.get_mut(ext_id)
        {
            w.view_closed_at = Some(closed_at);
        }
    }

    pub fn reap_idle(&self) -> Vec<String> {
        self.reap_idle_at(Instant::now())
    }

    pub fn reap_idle_at(&self, now: Instant) -> Vec<String> {
        let Ok(mut workers) = self.workers.lock() else {
            return Vec::new();
        };
        let expired: Vec<String> = workers
            .iter()
            .filter_map(|(id, w)| {
                let closed_at = w.view_closed_at?;
                (now.saturating_duration_since(closed_at) >= self.idle_timeout).then(|| id.clone())
            })
            .collect();
        for id in &expired {
            if let Some(mut worker) = workers.remove(id) {
                worker.terminate();
            }
        }
        expired
    }

    pub fn active_worker_count(&self) -> usize {
        self.workers.lock().map(|w| w.len()).unwrap_or(0)
    }

    pub fn kill_worker(&self, ext_id: &str) {
        if let Ok(mut workers) = self.workers.lock()
            && let Some(mut w) = workers.remove(ext_id)
        {
            w.terminate();
        }
    }

    pub fn shutdown_all(&self) {
        if let Ok(mut workers) = self.workers.lock() {
            for (_, mut w) in workers.drain() {
                w.terminate();
            }
        }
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
    fn handles_invalid_json_and_crash_cleanly() {
        let host = ExtensionHost::new(Duration::from_millis(500), DEFAULT_IDLE_TIMEOUT);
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
        let host = ExtensionHost::new(Duration::from_millis(500), Duration::from_secs(60));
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
