use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::core::types::{
    ActionItem, ExecEnv, ExecOutcome, IconSource, PreviewContent, QueryContext, ResultItem,
    ViewMode,
};
use crate::platform::credentials::{delete_secret, read_secret, store_secret};
use crate::providers::Provider;

const MAX_STREAM_LINE_BYTES: usize = 256 * 1024;
const MAX_STREAM_RESPONSE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiBackend {
    OpenAiCompatible,
    Anthropic,
    Gemini,
    Ollama,
}

impl AiBackend {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" | "openaicompatible" | "deepseek" | "dsh" | "custom" => Self::OpenAiCompatible,
            "anthropic" | "claude" => Self::Anthropic,
            "gemini" | "google" => Self::Gemini,
            _ => Self::Ollama,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
        }
    }

    pub fn credential_target(&self) -> String {
        format!("Wincast/ai/{}", self.as_str())
    }

    pub fn default_endpoint(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "https://api.openai.com/v1/chat/completions",
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
            Self::Gemini => "https://generativelanguage.googleapis.com",
            Self::Ollama => "http://localhost:11434",
        }
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "gpt-4o-mini",
            Self::Anthropic => "claude-3-5-sonnet-latest",
            Self::Gemini => "gemini-2.0-flash",
            Self::Ollama => "llama3.2",
        }
    }

    pub fn requires_api_key(&self) -> bool {
        !matches!(self, Self::Ollama)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConfig {
    pub backend: AiBackend,
    pub endpoint: String,
    pub model: String,
    pub system_prompt: Option<String>,
}

impl AiConfig {
    pub fn for_backend(backend: AiBackend) -> Self {
        Self {
            backend,
            endpoint: backend.default_endpoint().into(),
            model: backend.default_model().into(),
            system_prompt: Some("Be concise and helpful.".into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiStreamEvent {
    Delta(String),
    Done,
    Error(String),
    Cancelled,
}

#[derive(Clone)]
pub struct AiStreamHandle {
    cancel: Arc<AtomicBool>,
}

impl AiStreamHandle {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

impl Drop for AiStreamHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

pub fn save_api_key(backend: AiBackend, api_key: &str) -> Result<()> {
    store_secret(&backend.credential_target(), api_key)
}

pub fn load_api_key(backend: AiBackend) -> Result<Option<String>> {
    read_secret(&backend.credential_target())
}

pub fn clear_api_key(backend: AiBackend) -> Result<()> {
    delete_secret(&backend.credential_target())
}

pub fn start_stream(
    config: AiConfig,
    prompt: String,
    on_chunk: Box<dyn Fn(AiStreamEvent) + Send>,
) -> AiStreamHandle {
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = AiStreamHandle {
        cancel: Arc::clone(&cancel),
    };
    thread::spawn(move || {
        if let Err(err) = run_stream_blocking(&config, &prompt, &cancel, &on_chunk) {
            if cancel.load(Ordering::SeqCst) {
                on_chunk(AiStreamEvent::Cancelled);
            } else {
                on_chunk(AiStreamEvent::Error(err.to_string()));
            }
        }
    });
    handle
}

pub fn is_loopback_endpoint(endpoint: &str) -> bool {
    let lower = endpoint.trim().to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close) = after_open.find(']') else {
            return false;
        };
        let after_close = &after_open[close + 1..];
        if !after_close.is_empty() && !after_close.starts_with(':') {
            return false;
        }
        &authority[..close + 2]
    } else {
        if authority.matches(':').count() > 1 {
            return false;
        }
        authority.split(':').next().unwrap_or("")
    };
    host == "localhost" || host == "127.0.0.1" || host == "[::1]"
}

pub fn resolve_openai_chat_url(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

fn run_stream_blocking(
    config: &AiConfig,
    prompt: &str,
    cancel: &AtomicBool,
    on_chunk: &dyn Fn(AiStreamEvent),
) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        on_chunk(AiStreamEvent::Cancelled);
        return Ok(());
    }
    let allow_keyless_local = matches!(config.backend, AiBackend::OpenAiCompatible)
        && is_loopback_endpoint(&config.endpoint);
    let api_key = if config.backend.requires_api_key() {
        match load_api_key(config.backend)?.filter(|k| !k.trim().is_empty()) {
            Some(k) => k,
            None if allow_keyless_local => String::new(),
            None => {
                return Err(anyhow!(
                    "Missing API key in Credential Manager ({})",
                    config.backend.credential_target()
                ));
            }
        }
    } else {
        String::new()
    };

    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_send_body(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .build(),
    );

    let response = match config.backend {
        AiBackend::OpenAiCompatible => {
            let mut msgs = Vec::new();
            if let Some(sys) = &config.system_prompt {
                msgs.push(serde_json::json!({ "role": "system", "content": sys }));
            }
            msgs.push(serde_json::json!({ "role": "user", "content": prompt }));
            let url = resolve_openai_chat_url(&config.endpoint);
            let mut req = agent.post(&url).header("Accept", "text/event-stream");
            if !api_key.is_empty() {
                req = req.header("Authorization", &format!("Bearer {api_key}"));
            }
            req.send_json(
                serde_json::json!({ "model": config.model, "stream": true, "messages": msgs }),
            )?
        }
        AiBackend::Anthropic => {
            let mut body = serde_json::json!({
                "model": config.model, "max_tokens": 1024, "stream": true,
                "messages": [{ "role": "user", "content": prompt }],
            });
            if let Some(sys) = &config.system_prompt {
                body["system"] = serde_json::json!(sys);
            }
            agent
                .post(&config.endpoint)
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
                .header("Accept", "text/event-stream")
                .send_json(body)?
        }
        AiBackend::Gemini => {
            let url = format!(
                "{}/v1beta/models/{}:streamGenerateContent?alt=sse",
                config.endpoint.trim_end_matches('/'),
                config.model
            );
            let mut body = serde_json::json!({ "contents": [{ "parts": [{ "text": prompt }] }] });
            if let Some(sys) = config
                .system_prompt
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                body["systemInstruction"] = serde_json::json!({ "parts": [{ "text": sys }] });
            }
            agent
                .post(&url)
                .header("x-goog-api-key", &api_key)
                .header("Accept", "text/event-stream")
                .send_json(body)?
        }
        AiBackend::Ollama => {
            let url = format!("{}/api/chat", config.endpoint.trim_end_matches('/'));
            let mut msgs = Vec::new();
            if let Some(sys) = config
                .system_prompt
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                msgs.push(serde_json::json!({ "role": "system", "content": sys }));
            }
            msgs.push(serde_json::json!({ "role": "user", "content": prompt }));
            agent.post(&url).send_json(
                serde_json::json!({ "model": config.model, "stream": true, "messages": msgs }),
            )?
        }
    };

    let mut reader = BufReader::new(response.into_body().into_reader());
    let mut finished = false;
    let mut total_bytes = 0usize;
    loop {
        if cancel.load(Ordering::SeqCst) {
            on_chunk(AiStreamEvent::Cancelled);
            return Ok(());
        }
        let Some(line) = read_bounded_line(&mut reader, MAX_STREAM_LINE_BYTES)? else {
            break;
        };
        total_bytes = total_bytes.saturating_add(line.len() + 1);
        if total_bytes > MAX_STREAM_RESPONSE_BYTES {
            return Err(anyhow!(
                "AI response exceeded {} KiB limit",
                MAX_STREAM_RESPONSE_BYTES / 1024
            ));
        }
        if let Some(ev) = parse_stream_line(config.backend, &line) {
            let is_done = matches!(ev, AiStreamEvent::Done);
            on_chunk(ev);
            if is_done {
                finished = true;
                break;
            }
        }
    }
    if !finished && !cancel.load(Ordering::SeqCst) {
        on_chunk(AiStreamEvent::Done);
    }
    Ok(())
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut saw_data = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if !saw_data {
                return Ok(None);
            }
            break;
        }
        saw_data = true;
        let newline = available.iter().position(|&b| b == b'\n');
        let content_len = newline.unwrap_or(available.len());
        if buf.len() + content_len > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("AI stream line exceeded {max_bytes} bytes"),
            ));
        }
        buf.extend_from_slice(&available[..content_len]);
        let consumed = newline.map_or(available.len(), |pos| pos + 1);
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

pub fn parse_stream_line(backend: AiBackend, line: &str) -> Option<AiStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') || trimmed.starts_with("event:") {
        return None;
    }
    let payload = match backend {
        AiBackend::Ollama => trimmed,
        _ => trimmed.strip_prefix("data:")?.trim(),
    };
    if payload == "[DONE]" {
        return Some(AiStreamEvent::Done);
    }
    let json: serde_json::Value = serde_json::from_str(payload).ok()?;
    match backend {
        AiBackend::OpenAiCompatible => json
            .pointer("/choices/0/delta/content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| AiStreamEvent::Delta(s.to_string())),
        AiBackend::Anthropic => match json.get("type").and_then(|v| v.as_str()) {
            Some("content_block_delta") => json
                .pointer("/delta/text")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| AiStreamEvent::Delta(s.to_string())),
            Some("message_stop") => Some(AiStreamEvent::Done),
            _ => None,
        },
        AiBackend::Gemini => {
            if let Some(t) = json
                .pointer("/candidates/0/content/parts/0/text")
                .and_then(|v| v.as_str())
                && !t.is_empty()
            {
                return Some(AiStreamEvent::Delta(t.to_string()));
            }
            json.pointer("/candidates/0/finishReason")
                .and_then(|v| v.as_str())
                .map(|_| AiStreamEvent::Done)
        }
        AiBackend::Ollama => {
            if let Some(t) = json.pointer("/message/content").and_then(|v| v.as_str())
                && !t.is_empty()
            {
                return Some(AiStreamEvent::Delta(t.to_string()));
            }
            (json.get("done").and_then(|v| v.as_bool()) == Some(true))
                .then_some(AiStreamEvent::Done)
        }
    }
}

pub struct AiChatProvider {
    config: Arc<RwLock<AiConfig>>,
}

impl Default for AiChatProvider {
    fn default() -> Self {
        Self::new(AiConfig::for_backend(AiBackend::Ollama))
    }
}

impl AiChatProvider {
    pub fn new(config: AiConfig) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
        }
    }
    pub fn new_shared(config: Arc<RwLock<AiConfig>>) -> Self {
        Self { config }
    }
    pub fn shared_config(&self) -> Arc<RwLock<AiConfig>> {
        Arc::clone(&self.config)
    }
    pub fn config(&self) -> AiConfig {
        self.config
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|_| AiConfig::for_backend(AiBackend::Ollama))
    }

    pub fn build_prompt_for_item(item_id: &str, clipboard: Option<&str>) -> Option<String> {
        let clip = clipboard.unwrap_or("").trim();
        if let Some(rest) = item_id.strip_prefix("ai:ask:") {
            let q = rest.trim();
            return (!q.is_empty()).then(|| q.to_string());
        }
        match item_id {
            "ai:fix_grammar" => Some(format!(
                "Fix grammar and clarity, returning only the improved text:\n\n{clip}"
            )),
            "ai:summarize_clipboard" => Some(format!(
                "Summarize the following text concisely in bullet points:\n\n{clip}"
            )),
            "ai:explain_code" => Some(format!(
                "Explain what this code does, step by step:\n\n```\n{clip}\n```"
            )),
            _ => None,
        }
    }
}

impl Provider for AiChatProvider {
    fn id(&self) -> &'static str {
        "ai_chat"
    }
    fn prefix(&self) -> Option<&'static str> {
        Some("ai ")
    }
    fn supports_mode(&self, mode: &ViewMode) -> bool {
        matches!(mode, ViewMode::Root | ViewMode::AiChat)
    }

    fn query(&self, ctx: &QueryContext) -> Vec<ResultItem> {
        if ctx.is_cancelled() {
            return Vec::new();
        }
        let in_ai = matches!(ctx.mode, ViewMode::AiChat);
        let stripped = ctx.raw_query.trim_start().strip_prefix("ai ");
        let prompt = if in_ai {
            ctx.query.trim()
        } else {
            stripped.unwrap_or(&ctx.query).trim()
        };
        let cfg = self.config();

        let mut items = Vec::new();
        if (in_ai || stripped.is_some()) && !prompt.is_empty() {
            items.push(ai_item(
                format!("ai:ask:{prompt}"),
                format!("Ask AI: {prompt}"),
                format!("{} · {}", cfg.backend.as_str(), cfg.model),
                960,
            ));
        }
        let presets = [
            ("ai:ask", "Ask AI", "Open AI Chat mode", 760),
            (
                "ai:fix_grammar",
                "Fix Grammar",
                "Improve clipboard text grammar",
                740,
            ),
            (
                "ai:summarize_clipboard",
                "Summarize Clipboard",
                "Summarize text on clipboard",
                730,
            ),
            (
                "ai:explain_code",
                "Explain Code",
                "Explain code from clipboard",
                720,
            ),
        ];
        let q_low = prompt.to_lowercase();
        for (id, title, subtitle, score) in presets {
            if in_ai
                || stripped.is_some()
                || (!q_low.is_empty() && title.to_lowercase().contains(&q_low))
            {
                items.push(ai_item(id.into(), title.into(), subtitle.into(), score));
            }
        }
        items
    }

    fn execute(&self, item_id: &str, action_id: &str, env: &ExecEnv) -> Result<ExecOutcome> {
        if item_id == "ai:ask" {
            return Ok(ExecOutcome::SwitchMode(ViewMode::AiChat));
        }
        let needs_clip = matches!(
            item_id,
            "ai:fix_grammar" | "ai:summarize_clipboard" | "ai:explain_code"
        );
        let clip = if needs_clip {
            env.clipboard_text
                .clone()
                .or_else(crate::platform::paste::read_clipboard_text)
        } else {
            env.clipboard_text.clone()
        };
        let prompt = Self::build_prompt_for_item(item_id, clip.as_deref())
            .ok_or_else(|| anyhow!("unknown AI command: {item_id}"))?;
        if matches!(
            item_id,
            "ai:fix_grammar" | "ai:summarize_clipboard" | "ai:explain_code"
        ) && clip.as_deref().unwrap_or("").trim().is_empty()
        {
            return Ok(ExecOutcome::Toast("Clipboard is empty".into()));
        }
        if action_id == "copy_prompt" {
            return Ok(ExecOutcome::CopyAndToast {
                text: prompt,
                toast: "Copied AI prompt".into(),
            });
        }
        Ok(ExecOutcome::ShowPreview(PreviewContent::AiStream {
            prompt,
            response: String::new(),
            loading: true,
        }))
    }
}

fn ai_item(id: String, title: String, subtitle: String, score: i64) -> ResultItem {
    ResultItem {
        id,
        provider_id: "ai_chat",
        title,
        subtitle,
        badge: "AI".into(),
        icon: IconSource::Symbol("ai".into()),
        score,
        preview: PreviewContent::None,
        actions: vec![
            ActionItem::new("run", "Ask AI", "Enter"),
            ActionItem::new("copy_prompt", "Copy Prompt", "Ctrl+Shift+C"),
        ],
        keywords: vec!["ai".into(), "chat".into(), "llm".into()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openai_and_anthropic_sse_chunks() {
        let oa = r#"data: {"choices":[{"delta":{"content":"Hello"}}]}"#;
        assert_eq!(
            parse_stream_line(AiBackend::OpenAiCompatible, oa),
            Some(AiStreamEvent::Delta("Hello".into()))
        );
        assert_eq!(
            parse_stream_line(AiBackend::OpenAiCompatible, "data: [DONE]"),
            Some(AiStreamEvent::Done)
        );
        assert_eq!(
            parse_stream_line(AiBackend::OpenAiCompatible, ": keepalive"),
            None
        );

        let ant =
            r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"world"}}"#;
        assert_eq!(
            parse_stream_line(AiBackend::Anthropic, ant),
            Some(AiStreamEvent::Delta("world".into()))
        );
        assert_eq!(
            parse_stream_line(AiBackend::Anthropic, r#"data: {"type":"message_stop"}"#),
            Some(AiStreamEvent::Done)
        );
    }

    #[test]
    fn parses_gemini_and_ollama_chunks() {
        let gem = r#"data: {"candidates":[{"content":{"parts":[{"text":"Rust"}]}}]}"#;
        assert_eq!(
            parse_stream_line(AiBackend::Gemini, gem),
            Some(AiStreamEvent::Delta("Rust".into()))
        );
        assert_eq!(
            parse_stream_line(
                AiBackend::Gemini,
                r#"data: {"candidates":[{"finishReason":"STOP"}]}"#
            ),
            Some(AiStreamEvent::Done)
        );

        let ol = r#"{"message":{"role":"assistant","content":"Local"},"done":false}"#;
        assert_eq!(
            parse_stream_line(AiBackend::Ollama, ol),
            Some(AiStreamEvent::Delta("Local".into()))
        );
        assert_eq!(
            parse_stream_line(AiBackend::Ollama, r#"{"done":true}"#),
            Some(AiStreamEvent::Done)
        );
    }

    #[test]
    fn builds_credential_targets_and_quick_prompts() {
        assert_eq!(
            AiBackend::OpenAiCompatible.credential_target(),
            "Wincast/ai/openai"
        );
        assert_eq!(
            AiBackend::Anthropic.credential_target(),
            "Wincast/ai/anthropic"
        );
        assert_eq!(AiBackend::Gemini.credential_target(), "Wincast/ai/gemini");
        assert!(!AiBackend::Ollama.requires_api_key());
        let p =
            AiChatProvider::build_prompt_for_item("ai:explain_code", Some("fn main() {}")).unwrap();
        assert!(p.contains("fn main() {}"));
    }

    #[test]
    fn resolves_openai_chat_urls_and_loopback_endpoints() {
        assert_eq!(
            resolve_openai_chat_url("http://127.0.0.1:3425/v1"),
            "http://127.0.0.1:3425/v1/chat/completions"
        );
        assert_eq!(
            resolve_openai_chat_url("http://127.0.0.1:8326/v1/"),
            "http://127.0.0.1:8326/v1/chat/completions"
        );
        assert_eq!(
            resolve_openai_chat_url("https://api.openai.com/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_openai_chat_url("https://api.deepseek.com"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert!(is_loopback_endpoint("http://127.0.0.1:3425/v1"));
        assert!(is_loopback_endpoint("http://localhost:8326/v1"));
        assert!(is_loopback_endpoint("http://[::1]:11434/v1"));
        assert!(!is_loopback_endpoint("http://localhost:80@evil.example/v1"));
        assert!(!is_loopback_endpoint("http://localhost.evil.example/v1"));
        assert!(!is_loopback_endpoint("https://api.deepseek.com/v1"));
        assert_eq!(
            AiBackend::from_str_lossy("deepseek"),
            AiBackend::OpenAiCompatible
        );
    }
}
