use crate::extensions::ai_chat::{AiConfig, AiStreamEvent, start_stream};
use anyhow::{Result, anyhow};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const AI_TRANSFORM_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_AI_RESPONSE_BYTES: usize = 512 * 1024;

pub fn sanitize_ai_paste_output(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip a single wrapping markdown code fence if the model emitted one
    if s.starts_with("```")
        && s.ends_with("```")
        && s.len() >= 6
        && let Some(first_nl) = s.find('\n')
    {
        let inner = &s[first_nl + 1..s.len() - 3];
        s = inner.trim().to_string();
    }
    // Strip matching straight quotes only if the entire output is a single quoted line
    if !s.contains('\n')
        && s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('“') && s.ends_with('”')))
    {
        let mut chars = s.chars();
        chars.next();
        chars.next_back();
        s = chars.as_str().trim().to_string();
    }
    s
}

pub(super) fn run_ai_transform_blocking(
    config: &AiConfig,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<String> {
    let mut cfg = config.clone();
    cfg.system_prompt = Some(system_prompt.to_string());

    let (tx, rx) = mpsc::channel::<AiStreamEvent>();
    let handle = start_stream(
        cfg,
        user_prompt.to_string(),
        Box::new(move |ev| {
            let _ = tx.send(ev);
        }),
    );

    let deadline = Instant::now() + AI_TRANSFORM_TIMEOUT;
    let mut buf = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            handle.cancel();
            return Err(anyhow!("AI request timed out after 45 seconds"));
        }
        match rx.recv_timeout(remaining) {
            Ok(AiStreamEvent::Delta(d)) => {
                if buf.len().saturating_add(d.len()) > MAX_AI_RESPONSE_BYTES {
                    handle.cancel();
                    return Err(anyhow!("AI response exceeded the 512 KiB limit"));
                }
                buf.push_str(&d);
            }
            Ok(AiStreamEvent::Done) => break,
            Ok(AiStreamEvent::Error(e)) => return Err(anyhow!(e)),
            Ok(AiStreamEvent::Cancelled) => return Err(anyhow!("AI request cancelled")),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                handle.cancel();
                return Err(anyhow!("AI request timed out after 45 seconds"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                handle.cancel();
                return Err(anyhow!("AI stream ended before completion"));
            }
        }
    }
    let cleaned = sanitize_ai_paste_output(&buf);
    if cleaned.is_empty() {
        return Err(anyhow!("AI returned empty text"));
    }
    Ok(cleaned)
}
