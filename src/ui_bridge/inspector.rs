use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::{Color, ComponentHandle, Image, ModelRc, SharedString, Weak};

use super::{model_of, start_ai_canvas_stream};
use crate::app_state::{
    SharedRuntime, UiState, effective_scale_factor, enter_mode, execute_selected_action,
    handle_outcome, handle_query_changed, physical_icon_px, rgba_to_image, rgba_to_image_sized,
    show_toast, submit_query,
};
use crate::core::types::{ClipboardFilter, IconSource, PreviewContent, ResultItem, ViewMode};
use crate::inspector::{ChipAction, InspectorSnapshot, PreviewChip};
use crate::platform::paste::copy_text_to_clipboard;
use crate::providers::utilities::parse_color;
use crate::providers::window_commands::execute_snap_by_id;
use crate::{AppWindow, UiMetaRow, UiPreviewChip, UiStatItem};

pub fn resolve_row_swatch(item: &ResultItem) -> (Color, bool) {
    if matches!(item.provider_id, "utilities" | crate::plugins::PROVIDER_ID)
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
    let (img, has_img, img_meta, async_loading) = if let Some(ref image) = snap.image {
        (rgba_to_image(image), true, None, false)
    } else if let Some(ref path) = snap.image_path {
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
    win.set_preview_stats(model_of(win.get_preview_stats(), stats));

    win.set_preview_chips_title(SharedString::from(snap.chips_title.as_str()));
    let chips: Vec<_> = snap.chips.iter().map(UiPreviewChip::from).collect();
    win.set_preview_chips(model_of(win.get_preview_chips(), chips));

    let meta_rows: Vec<UiMetaRow> = snap
        .meta
        .iter()
        .map(|m| UiMetaRow {
            label: SharedString::from(m.label.as_str()),
            value: SharedString::from(m.value.as_str()),
        })
        .collect();
    win.set_preview_meta(model_of(win.get_preview_meta(), meta_rows));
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

fn resolve_static_icon(
    rt: &Arc<SharedRuntime>,
    src: &IconSource,
    item_id: &str,
    target_px: u32,
) -> (Image, bool, SharedString) {
    match src {
        IconSource::None => (Image::default(), false, SharedString::new()),
        IconSource::Symbol(sym) => (Image::default(), false, SharedString::from(sym.as_str())),
        IconSource::ShellPath(p) => rt.icons.get_cached(p).map_or_else(
            || {
                let fallback = if item_id.starts_with("file:") {
                    "file"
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
