use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};

use crate::app_state::{
    SharedRuntime, UiState, cancel_ai_stream, effective_scale_factor, enter_mode,
    execute_selected_action, handle_outcome, handle_query_changed, paste_or_warn, physical_icon_px,
    rgba_to_image, rgba_to_image_sized, show_toast, submit_query,
};
use crate::core::storage::Storage;
use crate::core::types::{
    ClipboardFilter, ExecEnv, IconSource, PreviewContent, ResultItem, ViewMode,
};
use crate::extensions::ai_chat::{AiStreamEvent, start_stream};
use crate::inspector::{
    ChipAction, InspectorSnapshot, PreviewChip, build_favorites_dock, parse_ai_markdown_blocks,
};
use crate::platform::paste::copy_text_to_clipboard;
use crate::providers::utilities::parse_color;
use crate::providers::window_commands::execute_snap_by_id;
use crate::{AppWindow, UiAiBlock, UiDockItem, UiMetaRow, UiPreviewChip, UiStatItem};

pub fn resolve_row_swatch(item: &ResultItem) -> (Color, bool) {
    if item.provider_id == "utilities"
        && item.badge == "Color"
        && let Some((r, g, b)) = parse_color(&item.title)
    {
        return (Color::from_rgb_u8(r, g, b), true);
    }
    if item.provider_id == "clipboard"
        && let PreviewContent::Text(ref t) = item.preview
        && let Some((r, g, b)) = parse_color(t.trim())
    {
        return (Color::from_rgb_u8(r, g, b), true);
    }
    (Color::from_argb_u8(0, 0, 0, 0), false)
}

pub fn sync_action_target_header(rt: &Arc<SharedRuntime>, win: &AppWindow, item: &ResultItem) {
    win.set_action_target_title(SharedString::from(item.title.as_str()));
    let sub = if !item.subtitle.is_empty() {
        item.subtitle.as_str()
    } else {
        item.badge.as_str()
    };
    win.set_action_target_subtitle(SharedString::from(sub));

    let (swatch, has_swatch) = resolve_row_swatch(item);
    win.set_action_target_swatch_color(swatch);
    win.set_action_target_has_swatch(has_swatch);

    let dpr = effective_scale_factor(rt, win);
    let target_px = physical_icon_px(28.0, dpr);
    let (icon, has_icon, key) = resolve_static_icon(rt, &item.icon, &item.id, target_px);
    win.set_action_target_icon(icon);
    win.set_action_target_has_icon(has_icon);
    win.set_action_target_icon_key(key);
}

pub fn clear_inspector_ui(win: &AppWindow) {
    win.set_show_preview(false);
    win.set_preview_title(SharedString::new());
    win.set_preview_subtitle(SharedString::new());
    win.set_preview_eyebrow(SharedString::new());
    win.set_preview_big_value(SharedString::new());
    win.set_preview_text(SharedString::new());
    win.set_preview_is_code(false);
    win.set_preview_is_hero_text(false);
    win.set_preview_copyable(false);
    win.set_preview_image(Image::default());
    win.set_has_preview_image(false);
    win.set_preview_loading(false);
    win.set_preview_icon(Image::default());
    win.set_preview_has_icon(false);
    win.set_preview_icon_key(SharedString::new());
    win.set_preview_has_swatch(false);
    win.set_preview_swatch_color(Color::from_argb_u8(0, 0, 0, 0));
    win.set_preview_stats(ModelRc::default());
    win.set_preview_chips_title(SharedString::new());
    win.set_preview_chips(ModelRc::default());
    win.set_preview_meta(ModelRc::default());
}

impl From<&PreviewChip> for UiPreviewChip {
    fn from(chip: &PreviewChip) -> Self {
        let (kind, payload) = match &chip.action {
            ChipAction::Action(id) => ("action", *id),
            ChipAction::Query(prefix) => ("query", *prefix),
            ChipAction::Ai(prompt) => ("ai", *prompt),
            ChipAction::Snap(id) => ("snap", *id),
            ChipAction::Copy(text) => ("copy", text.as_str()),
        };
        Self {
            label: chip.label.as_str().into(),
            kind: kind.into(),
            payload: payload.into(),
        }
    }
}

pub fn apply_inspector_snapshot(
    rt: &Arc<SharedRuntime>,
    win: &AppWindow,
    snap: &InspectorSnapshot,
) {
    win.set_show_preview(true);
    win.set_preview_title(SharedString::from(snap.title.as_str()));
    win.set_preview_subtitle(SharedString::from(snap.subtitle.as_str()));
    win.set_preview_eyebrow(SharedString::from(snap.eyebrow.as_str()));
    win.set_preview_big_value(SharedString::from(snap.big_value.as_str()));
    win.set_preview_is_code(snap.is_code);
    win.set_preview_is_hero_text(snap.is_hero_text);
    win.set_preview_copyable(snap.copyable);

    if let Some((r, g, b)) = snap.swatch_rgb {
        win.set_preview_has_swatch(true);
        win.set_preview_swatch_color(Color::from_rgb_u8(r, g, b));
    } else {
        win.set_preview_has_swatch(false);
        win.set_preview_swatch_color(Color::from_argb_u8(0, 0, 0, 0));
    }

    let preview_gen = rt.icons.next_preview_gen();
    let dpr = effective_scale_factor(rt, win);
    let preview_img_px = physical_icon_px(380.0, dpr);
    let (img, has_img, img_meta, async_loading) = if let Some(ref path) = snap.image_path {
        if let Some(hit) = rt.icons.get_cached_png_preview(path, preview_img_px) {
            (rgba_to_image(&hit.icon), true, Some(hit.meta_text), false)
        } else {
            let w_weak = win.as_weak();
            let rt_icons = Arc::clone(&rt.icons);
            let snap_text_empty = snap.text.is_empty();
            rt.icons.request_png_preview(
                preview_gen,
                path.clone(),
                preview_img_px,
                Box::new(move |done_gen, maybe_bmp| {
                    let _ = slint::invoke_from_event_loop(move || {
                        if !rt_icons.is_preview_gen_current(done_gen) {
                            return;
                        }
                        let Some(w) = w_weak.upgrade() else { return };
                        if !w.get_is_open() || w.get_settings_open() {
                            return;
                        }
                        w.set_preview_loading(false);
                        if let Some(bmp) = maybe_bmp {
                            w.set_preview_image(rgba_to_image(&bmp.icon));
                            w.set_has_preview_image(true);
                            if snap_text_empty {
                                w.set_preview_text(SharedString::from(bmp.meta_text.as_str()));
                            }
                        }
                    });
                }),
            );
            (Image::default(), false, None, true)
        }
    } else {
        (Image::default(), false, None, false)
    };
    win.set_preview_loading(snap.loading || async_loading);
    win.set_preview_image(img);
    win.set_has_preview_image(has_img);

    if snap.text.is_empty() {
        win.set_preview_text(SharedString::from(img_meta.as_deref().unwrap_or("")));
    } else {
        win.set_preview_text(SharedString::from(snap.text.as_str()));
    }

    let hero_px = physical_icon_px(48.0, dpr);
    let (hero_img, hero_has_icon, fallback_key) =
        resolve_static_icon(rt, &snap.icon_source, &snap.title, hero_px);
    let hero_key = if !snap.icon_key.is_empty() {
        SharedString::from(snap.icon_key.as_str())
    } else {
        fallback_key
    };
    win.set_preview_icon(hero_img);
    win.set_preview_has_icon(hero_has_icon);
    win.set_preview_icon_key(hero_key);

    let stats: Vec<UiStatItem> = snap
        .stats
        .iter()
        .map(|(v, l)| UiStatItem {
            value: SharedString::from(v.as_str()),
            label: SharedString::from(l.as_str()),
        })
        .collect();
    win.set_preview_stats(ModelRc::new(VecModel::from(stats)));

    win.set_preview_chips_title(SharedString::from(snap.chips_title.as_str()));
    let chips: Vec<_> = snap.chips.iter().map(UiPreviewChip::from).collect();
    win.set_preview_chips(ModelRc::new(VecModel::from(chips)));

    let meta_rows: Vec<UiMetaRow> = snap
        .meta
        .iter()
        .map(|m| UiMetaRow {
            label: SharedString::from(m.label.as_str()),
            value: SharedString::from(m.value.as_str()),
        })
        .collect();
    win.set_preview_meta(ModelRc::new(VecModel::from(meta_rows)));
}

pub fn refresh_favorites_dock(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    win_weak: &Weak<AppWindow>,
) {
    let settings = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let candidates = build_favorites_dock(rt, &settings);

    let dpr = effective_scale_factor(rt, win);
    let dock_px = physical_icon_px(40.0, dpr);
    let mut targets = Vec::with_capacity(candidates.len());
    let mut rows = Vec::with_capacity(candidates.len());
    let mut icon_jobs: Vec<(usize, String, String)> = Vec::new();

    for (idx, c) in candidates.into_iter().enumerate() {
        let (icon, has_icon, icon_key) = match &c.icon_source {
            IconSource::ShellPath(p) => rt.icons.get_cached_arc(p).map_or_else(
                || {
                    icon_jobs.push((idx, p.clone(), c.id.clone()));
                    (Image::default(), false, "open_window".to_string())
                },
                |hit| (rgba_to_image_sized(&hit, dock_px), true, String::new()),
            ),
            IconSource::Symbol(s) => (Image::default(), false, s.clone()),
            _ => (Image::default(), false, "script".to_string()),
        };
        rows.push(UiDockItem {
            id: SharedString::from(c.id.as_str()),
            provider_id: SharedString::from(c.provider_id),
            title: SharedString::from(c.title.as_str()),
            icon,
            has_icon,
            icon_key: SharedString::from(icon_key),
            slot_hint: SharedString::from(c.slot_hint.as_str()),
        });
        targets.push(c.into_launch_target());
    }

    ui.borrow_mut().dock_targets = targets;
    win.set_dock_items(ModelRc::new(VecModel::from(rows)));

    for (dock_idx, key, expected_id) in icon_jobs {
        let w_weak = win_weak.clone();
        rt.icons.request(
            key,
            Box::new(move |maybe_rgba| {
                let Some(rgba) = maybe_rgba else { return };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = w_weak.upgrade() else { return };
                    let model = w.get_dock_items();
                    if let Some(mut row) = model.row_data(dock_idx)
                        && row.id.as_str() == expected_id
                    {
                        row.icon = rgba_to_image_sized(&rgba, dock_px);
                        row.has_icon = true;
                        model.set_row_data(dock_idx, row);
                    }
                });
            }),
        );
    }
}

pub fn handle_launch_dock_item(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    idx: usize,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    let target = ui.borrow().dock_targets.get(idx).cloned();
    let Some((item_id, provider_id)) = target else {
        return;
    };
    let env = ExecEnv::new(
        rt.host.previous_hwnd(),
        Arc::clone(&rt.storage),
        Storage::data_dir(),
    )
    .with_target_monitor(rt.host.active_monitor());
    match rt.engine.execute(provider_id, &item_id, "", &env) {
        Ok(outcome) => handle_outcome(rt, ui, win_weak, &win, outcome),
        Err(err) => show_toast(ui, win_weak, &win, &format!("Error: {err}"), true),
    }
}

pub fn handle_reorder_dock_item(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    from_idx: usize,
    to_idx: usize,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    let visible_ids: Vec<String> = ui
        .borrow()
        .dock_targets
        .iter()
        .map(|(id, _)| id.clone())
        .collect();

    let mut next = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if !next.reorder_dock_favorites(&visible_ids, from_idx, to_idx) {
        return;
    }

    let save_res = {
        let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
        next.save(&storage)
    };
    if let Err(err) = save_res {
        show_toast(ui, win_weak, &win, &format!("Save failed: {err}"), true);
        return;
    }

    rt.engine
        .update_prefs(|p| p.favorites = next.favorites.clone());
    *rt.settings.write().unwrap_or_else(|e| e.into_inner()) = next;
    refresh_favorites_dock(rt, ui, &win, win_weak);
    crate::settings_ui::refresh_settings_lists(rt, &win);

    if win.get_query().is_empty() && win.get_mode_label().is_empty() {
        submit_query(rt, ui, &win, String::new());
    }
}

pub fn handle_clipboard_filter_selected(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    filter_idx: i32,
) {
    let next = ClipboardFilter::from_index(filter_idx);
    rt.engine.update_prefs(|p| p.clipboard_filter = next);
    win.set_clipboard_filter(next.as_index());
    submit_query(rt, ui, win, win.get_query().to_string());
}

pub fn handle_cycle_clipboard_filter(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
    forward: bool,
) {
    let mut next = ClipboardFilter::All;
    rt.engine.update_prefs(|p| {
        p.clipboard_filter = p.clipboard_filter.cycle(forward);
        next = p.clipboard_filter;
    });
    win.set_clipboard_filter(next.as_index());
    submit_query(rt, ui, win, win.get_query().to_string());
}

pub fn handle_preview_chip_clicked(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    win: &AppWindow,
    kind: &str,
    payload: &str,
) {
    match kind {
        "action" => {
            execute_selected_action(rt, ui, win_weak, Some(payload.to_string()));
        }
        "query" => {
            win.set_query(SharedString::from(payload));
            handle_query_changed(rt, ui, win, payload.to_string());
            win.invoke_focus_input();
        }
        "ai" => {
            enter_mode(rt, ui, win, ViewMode::AiChat, payload.to_string());
            start_ai_canvas_stream(rt, win_weak, win, payload.to_string());
        }
        "snap" => match execute_snap_by_id(payload, rt.host.previous_hwnd()) {
            Ok(outcome) => handle_outcome(rt, ui, win_weak, win, outcome),
            Err(err) => show_toast(ui, win_weak, win, &format!("Error: {err}"), true),
        },
        "copy" => match copy_text_to_clipboard(payload, true) {
            Ok(()) => show_toast(ui, win_weak, win, "Copied to clipboard", false),
            Err(err) => show_toast(ui, win_weak, win, &format!("Copy failed: {err}"), true),
        },
        _ => {}
    }
}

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
struct AiStreamAcc {
    text: String,
    done: bool,
    cancelled: bool,
    flush_scheduled: bool,
}

struct AiFlush {
    text: Option<String>,
    done: bool,
}

impl AiStreamAcc {
    fn push(&mut self, event: AiStreamEvent) -> bool {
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

    fn flush(&mut self, stream_gen: u64, current_gen: u64) -> Option<AiFlush> {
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
    let text = win.get_ai_response().to_string();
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
    paste_or_warn(rt, ui, win_weak, win, Ok(text));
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

fn resolve_static_icon(
    rt: &Arc<SharedRuntime>,
    src: &IconSource,
    item_id: &str,
    target_px: u32,
) -> (Image, bool, SharedString) {
    match src {
        IconSource::None => (Image::default(), false, SharedString::new()),
        IconSource::Symbol(sym) => (Image::default(), false, SharedString::from(sym.as_str())),
        IconSource::ShellPath(p) => rt.icons.get_cached_arc(p).map_or_else(
            || {
                let fallback = if item_id.starts_with("file:") {
                    "files"
                } else {
                    "open_window"
                };
                (Image::default(), false, SharedString::from(fallback))
            },
            |hit| {
                (
                    rgba_to_image_sized(&hit, target_px),
                    true,
                    SharedString::new(),
                )
            },
        ),
        IconSource::PngPath(p) => rt.icons.get_cached_png_thumb(p).map_or_else(
            || (Image::default(), false, SharedString::from("image")),
            |hit| {
                (
                    rgba_to_image_sized(&hit, target_px),
                    true,
                    SharedString::new(),
                )
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AiStreamEvent::*;

    #[test]
    fn preview_chip_wire_values_match_click_handlers() {
        for (action, kind, payload) in [
            (ChipAction::Action("copy"), "action", "copy"),
            (ChipAction::Query("f "), "query", "f "),
            (ChipAction::Ai("Explain"), "ai", "Explain"),
            (ChipAction::Snap("wm:left_half"), "snap", "wm:left_half"),
            (ChipAction::Copy("#60CDFF".into()), "copy", "#60CDFF"),
        ] {
            let chip = UiPreviewChip::from(&PreviewChip {
                label: "Label".into(),
                action,
            });
            assert_eq!(chip.label.as_str(), "Label");
            assert_eq!(chip.kind.as_str(), kind);
            assert_eq!(chip.payload.as_str(), payload);
        }
    }

    #[test]
    fn ai_stream_coalesces_deltas_and_rejects_cancelled_generation() {
        let mut old = AiStreamAcc::default();
        assert!(old.push(Delta("Start\n```rs\n  let ".into())));
        assert!(!old.push(Delta("x = 1;".into())));
        let partial = old.flush(1, 1).unwrap();
        assert!(!partial.done);
        assert_eq!(
            parse_ai_markdown_blocks(&partial.text.unwrap()),
            [("Start".into(), false), ("  let x = 1;".into(), true)]
        );
        assert!(old.push(Delta("\n```\nEnd".into())));
        assert!(!old.push(Cancelled));
        assert!(old.flush(1, 2).is_none());

        let mut cancelled = AiStreamAcc::default();
        assert!(cancelled.push(Delta("discard".into())));
        assert!(!cancelled.push(Cancelled));
        let stopped = cancelled.flush(2, 2).unwrap();
        assert!(stopped.done && stopped.text.is_none());

        let mut current = AiStreamAcc::default();
        assert!(current.push(Delta("New\n```".into())));
        assert!(!current.push(Delta("js\n  run();\n```\nOK".into())));
        assert!(!current.push(Done));
        let answer = current.flush(3, 3).unwrap();
        assert!(answer.done);
        assert_eq!(
            parse_ai_markdown_blocks(&answer.text.unwrap()),
            [
                ("New".into(), false),
                ("  run();".into(), true),
                ("OK".into(), false)
            ]
        );
        let mut failed = AiStreamAcc::default();
        assert!(failed.push(Delta("Partial".into())));
        assert!(!failed.push(Error("offline".into())));
        let failure = failed.flush(4, 4).unwrap();
        assert!(failure.done);
        assert!(!failed.push(Delta("late".into())));
        assert_eq!(failure.text.as_deref(), Some("Partial\n\n[Error: offline]"));
    }
}
