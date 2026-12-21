use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use slint::{ModelRc, SharedString, VecModel, Weak};

use crate::app_state::{SharedRuntime, UiState, cancel_ai_stream, handle_outcome, show_toast};
use crate::core::types::ExecOutcome;
use crate::extensions::ai_chat::{AiStreamEvent, start_stream};
use crate::inspector::parse_ai_markdown_blocks;
use crate::platform::paste::copy_text_to_clipboard;
use crate::{AppWindow, UiAiBlock};

pub fn set_ai_response_with_blocks(win: &AppWindow, text: &str) {
    win.set_ai_response(SharedString::from(text));
    let blocks: Vec<UiAiBlock> = parse_ai_markdown_blocks(text)
        .into_iter()
        .map(|(t, is_code)| UiAiBlock {
            text: SharedString::from(t.as_str()),
            is_code,
        })
        .collect();
    win.set_ai_blocks(ModelRc::new(VecModel::from(blocks)));
}

#[derive(Default)]
pub(super) struct AiStreamAcc {
    text: String,
    done: bool,
    cancelled: bool,
    flush_scheduled: bool,
}

pub(super) struct AiFlush {
    pub(super) text: Option<String>,
    pub(super) done: bool,
}

impl AiStreamAcc {
    pub(super) fn push(&mut self, event: AiStreamEvent) -> bool {
        if self.done {
            return false;
        }
        match event {
            AiStreamEvent::Delta(chunk) => self.text.push_str(&chunk),
            AiStreamEvent::Done => self.done = true,
            AiStreamEvent::Error(e) => {
                self.text.push_str(&format!("\n\n[Error: {e}]"));
                self.done = true;
            }
            AiStreamEvent::Cancelled => {
                self.cancelled = true;
                self.done = true;
            }
        }
        !std::mem::replace(&mut self.flush_scheduled, true)
    }

    pub(super) fn flush(&mut self, stream_gen: u64, current_gen: u64) -> Option<AiFlush> {
        self.flush_scheduled = false;
        (stream_gen == current_gen).then(|| AiFlush {
            text: (!self.cancelled).then(|| self.text.clone()),
            done: self.done,
        })
    }
}

pub fn start_ai_canvas_stream(
    rt: &Arc<SharedRuntime>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    prompt: String,
) {
    cancel_ai_stream(rt);
    let stream_gen = rt
        .ai_stream_gen
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1);
    let config = rt
        .ai_config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let badge = format!("{} · {}", config.backend.as_str(), config.model);

    win.set_breadcrumb_text(SharedString::new());
    win.set_ai_panel_active(true);
    crate::app_state::sync_window_geometry_for_window(rt, win);
    win.set_ai_prompt(SharedString::from(prompt.as_str()));
    win.set_ai_response(SharedString::new());
    win.set_ai_blocks(ModelRc::default());
    win.set_ai_streaming(true);
    win.set_ai_model_badge(SharedString::from(badge));

    let w_weak = win_weak.clone();
    let rt_cb = Arc::clone(rt);
    let acc = Arc::new(Mutex::new(AiStreamAcc::default()));
    let handle = start_stream(
        config,
        prompt,
        Box::new(move |evt| {
            if !acc.lock().unwrap_or_else(|e| e.into_inner()).push(evt) {
                return;
            }
            let w_inner = w_weak.clone();
            let acc_inner = Arc::clone(&acc);
            let rt_inner = Arc::clone(&rt_cb);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(AiFlush { text, done }) = acc_inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .flush(stream_gen, rt_inner.ai_stream_gen.load(Ordering::SeqCst))
                else {
                    return;
                };
                if done {
                    let mut slot = rt_inner.ai_stream.lock().unwrap_or_else(|e| e.into_inner());
                    *slot = None;
                }
                if let Some(w) = w_inner.upgrade() {
                    if let Some(snapshot) = text {
                        set_ai_response_with_blocks(&w, &snapshot);
                    }
                    w.set_ai_streaming(!done);
                }
            });
        }),
    );
    let mut slot = rt.ai_stream.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(handle);
}

pub fn handle_ai_copy_answer(
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
) {
    let text = win.get_ai_response();
    if text.trim().is_empty() {
        return;
    }
    match copy_text_to_clipboard(&text, true) {
        Ok(()) => show_toast(ui, win_weak, win, "Copied AI answer", false),
        Err(e) => show_toast(ui, win_weak, win, &format!("Copy failed: {e}"), true),
    }
}

pub fn handle_ai_paste_answer(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
) {
    let text = win.get_ai_response().to_string();
    if text.trim().is_empty() {
        return;
    }
    handle_outcome(rt, ui, win_weak, win, ExecOutcome::PasteText(text));
}

pub fn handle_ai_regenerate(rt: &Arc<SharedRuntime>, win_weak: &Weak<AppWindow>, win: &AppWindow) {
    let prompt = win.get_ai_prompt().to_string();
    if !prompt.trim().is_empty() {
        start_ai_canvas_stream(rt, win_weak, win, prompt);
    }
}

pub fn handle_ai_clear_answer(rt: &Arc<SharedRuntime>, win: &AppWindow) {
    cancel_ai_stream(rt);
    win.set_ai_panel_active(false);
    crate::app_state::sync_window_geometry_for_window(rt, win);
    win.set_ai_prompt(SharedString::new());
    win.set_ai_response(SharedString::new());
    win.set_ai_blocks(ModelRc::default());
    win.set_ai_streaming(false);
    win.invoke_focus_input();
}
