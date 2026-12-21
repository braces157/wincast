use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use super::{AiBackend, AiStreamEvent};

const MAX_STREAM_LINE_BYTES: usize = 256 * 1024;
const MAX_STREAM_RESPONSE_BYTES: usize = 512 * 1024;

pub(super) fn terminal_event(result: Result<()>, cancel: &AtomicBool) -> AiStreamEvent {
    if cancel.load(Ordering::SeqCst) {
        AiStreamEvent::Cancelled
    } else {
        match result {
            Ok(()) => AiStreamEvent::Done,
            Err(error) => AiStreamEvent::Error(error.to_string()),
        }
    }
}

// Only deltas are delivered here. The caller owns the single terminal event,
// including failures while opening the connection or reading credentials.
pub(super) fn read_stream(
    mut reader: impl BufRead,
    backend: AiBackend,
    cancel: &AtomicBool,
    on_chunk: &dyn Fn(AiStreamEvent),
) -> Result<()> {
    let mut total_bytes = 0;
    while !cancel.load(Ordering::SeqCst) {
        let (line, bytes) = read_bounded_line(&mut reader, MAX_STREAM_LINE_BYTES)?
            .context("AI stream ended before completion")?;
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        total_bytes += bytes;
        ensure!(
            total_bytes <= MAX_STREAM_RESPONSE_BYTES,
            "AI response exceeded {} KiB limit",
            MAX_STREAM_RESPONSE_BYTES / 1024
        );
        let chunk = decode_chunk(backend, &line)?;
        if let Some(text) = chunk.text {
            on_chunk(AiStreamEvent::Delta(text));
        }
        if chunk.done {
            break;
        }
    }
    Ok(())
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> std::io::Result<Option<(String, usize)>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut bytes = 0;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if bytes == 0 {
                return Ok(None);
            }
            break;
        }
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
        bytes += consumed;
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    let text = String::from_utf8(buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(Some((text, bytes)))
}

#[derive(Default)]
struct Chunk {
    text: Option<String>,
    done: bool,
}

impl Chunk {
    fn new(text: Option<&Value>, done: bool) -> Result<Self> {
        let text = text
            .filter(|v| !v.is_null())
            .map(|v| v.as_str().context("Malformed AI text delta"))
            .transpose()?
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(Self { text, done })
    }
}

// Compatibility API for inspecting one event. Streaming uses both fields
// when a provider places final text and completion in the same record.
pub fn parse_stream_line(backend: AiBackend, line: &str) -> Option<AiStreamEvent> {
    match decode_chunk(backend, line) {
        Ok(chunk) => chunk
            .text
            .map(AiStreamEvent::Delta)
            .or_else(|| chunk.done.then_some(AiStreamEvent::Done)),
        Err(error) => Some(AiStreamEvent::Error(error.to_string())),
    }
}

fn decode_chunk(backend: AiBackend, line: &str) -> Result<Chunk> {
    let line = line.trim();
    if line.is_empty()
        || line.starts_with(':')
        || line.starts_with("event:")
        || line.starts_with("id:")
        || line.starts_with("retry:")
    {
        return Ok(Chunk::default());
    }
    let payload = if backend == AiBackend::Ollama {
        line
    } else {
        line.strip_prefix("data:").unwrap_or(line).trim()
    };
    if backend == AiBackend::OpenAiCompatible && payload == "[DONE]" {
        return Chunk::new(None, true);
    }
    let json: Value = serde_json::from_str(payload).context("Malformed AI stream JSON")?;
    if json.get("error").is_some_and(|v| !v.is_null()) || json["type"] == "error" {
        let message = json
            .pointer("/error/message")
            .or_else(|| json.get("error").filter(|e| e.is_string()))
            .or_else(|| json.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Unknown error");
        bail!("AI provider error: {message}");
    }
    match backend {
        AiBackend::OpenAiCompatible => {
            let choices = json["choices"].as_array().context("Missing AI choices")?;
            if choices.is_empty() {
                return Ok(Chunk::default());
            }
            let choice = &choices[0];
            ensure!(
                choice["delta"].is_object() || choice["finish_reason"].is_string(),
                "Malformed AI choice"
            );
            Chunk::new(choice.pointer("/delta/content"), false)
        }
        AiBackend::Anthropic => match json["type"].as_str().context("Missing AI event type")? {
            "message_stop" => Chunk::new(None, true),
            "content_block_delta" => {
                let delta = json["delta"].as_object().context("Malformed AI delta")?;
                if delta.get("type").and_then(Value::as_str) == Some("text_delta") {
                    ensure!(json["delta"]["text"].is_string(), "Malformed AI text delta");
                }
                Chunk::new(delta.get("text"), false)
            }
            _ => Ok(Chunk::default()),
        },
        AiBackend::Gemini => {
            let candidate = json
                .pointer("/candidates/0")
                .context("Missing AI candidate")?;
            let done = candidate["finishReason"].is_string();
            let parts = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array);
            ensure!(parts.is_some() || done, "Malformed AI candidate");
            let mut text = String::new();
            for part in parts.into_iter().flatten() {
                if let Some(value) = part.get("text") {
                    text.push_str(value.as_str().context("Malformed AI text delta")?);
                }
            }
            Ok(Chunk {
                text: (!text.is_empty()).then_some(text),
                done,
            })
        }
        AiBackend::Ollama => {
            let done = json["done"]
                .as_bool()
                .context("Missing AI completion flag")?;
            ensure!(
                done || json["message"]["content"].is_string(),
                "Malformed AI message"
            );
            Chunk::new(json.pointer("/message/content"), done)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AiBackend::*;
    use AiStreamEvent::*;
    use std::cell::RefCell;

    fn events(backend: AiBackend, input: &str, cancel_on_delta: bool) -> Vec<AiStreamEvent> {
        let cancel = AtomicBool::new(false);
        let events = RefCell::new(Vec::new());
        let result = read_stream(input.as_bytes(), backend, &cancel, &|delta| {
            events.borrow_mut().push(delta);
            cancel.store(cancel_on_delta, Ordering::SeqCst);
        });
        let mut events = events.into_inner();
        events.push(terminal_event(result, &cancel));
        events
    }

    #[test]
    fn stream_emits_exactly_one_terminal_event() {
        let gemini = r#"data: {"candidates":[{"content":{"parts":[{"text":"a"},{"text":"b"}]},"finishReason":"STOP"}]}"#;
        let ollama = r#"{"message":{"content":"ab"},"done":true}"#;
        for (backend, input) in [(Gemini, gemini), (Ollama, ollama)] {
            assert_eq!(
                events(backend, &format!("{input}\r\n{input}"), false),
                [Delta("ab".into()), Done]
            );
            assert_eq!(
                events(backend, input, true),
                [Delta("ab".into()), Cancelled]
            );
        }
        let openai = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\r\n";
        assert_eq!(
            events(
                OpenAiCompatible,
                &format!(": ping\r\n{openai}\r\ndata: [DONE]\r\n"),
                false
            ),
            [Delta("ok".into()), Done]
        );
        assert!(matches!(
            &events(OpenAiCompatible, openai, false)[..],
            [Delta(_), Error(_)]
        ));
        assert_eq!(
            events(
                Anthropic,
                "event: message_stop\ndata: {\"type\":\"message_stop\"}",
                false
            ),
            [Done]
        );
        for backend in [OpenAiCompatible, Anthropic, Gemini, Ollama] {
            for payload in [
                "{",
                "{}",
                r#"{"error":{"message":"quota"}}"#,
                r#"{"error":"quota"}"#,
            ] {
                let line = if backend == Ollama {
                    payload.to_owned()
                } else {
                    format!("data: {payload}")
                };
                let errors = events(backend, &format!("{line}\ndata: [DONE]"), false);
                assert!(
                    matches!(&errors[..], [Error(msg)] if !payload.contains("quota") || msg.contains("quota"))
                );
            }
            assert!(matches!(&events(backend, "", false)[..], [Error(_)]));
        }
        let long = ":".repeat(MAX_STREAM_LINE_BYTES + 1);
        assert!(matches!(
            &events(OpenAiCompatible, &format!("{long}\ndata: [DONE]"), false)[..],
            [Error(_)]
        ));
        let full = format!("{}\r\n", ":".repeat(MAX_STREAM_LINE_BYTES - 2)).repeat(2);
        assert!(matches!(
            &events(OpenAiCompatible, &format!("{full}data: [DONE]"), false)[..],
            [Error(_)]
        ));
    }
}
