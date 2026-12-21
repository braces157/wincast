use super::SharedRuntime;
use crate::AppWindow;
use crate::core::types::IconSource;
use crate::platform::icons::{RgbaIcon, resample_rgba_lanczos3};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, SharedString, Weak};
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) fn effective_scale_factor(rt: &SharedRuntime, win: &AppWindow) -> f32 {
    rt.host
        .scale_factor_override()
        .unwrap_or_else(|| win.window().scale_factor().max(1.0))
}

pub(crate) fn physical_icon_px(logical_px: f32, dpr: f32) -> u32 {
    (logical_px * dpr.max(1.0)).round().max(16.0) as u32
}

enum IconRequest {
    Shell(String),
    PngThumb(PathBuf),
}

pub(super) struct PendingIconJob {
    row_idx: usize,
    expected_id: String,
    request: IconRequest,
}

pub(super) fn resolve_icon(
    rt: &Arc<SharedRuntime>,
    src: &IconSource,
    idx: usize,
    item_id: &str,
    row_icon_px: u32,
    row_thumb_px: u32,
    pending: &mut Vec<PendingIconJob>,
) -> (Image, bool, SharedString) {
    match src {
        IconSource::None => (Image::default(), false, SharedString::new()),
        IconSource::Symbol(sym) => (Image::default(), false, SharedString::from(sym.as_str())),
        IconSource::ShellPath(p) => rt.icons.get_cached_arc(p).map_or_else(
            || {
                pending.push(PendingIconJob {
                    row_idx: idx,
                    request: IconRequest::Shell(p.clone()),
                    expected_id: item_id.to_string(),
                });
                let fallback = if item_id.starts_with("file:") {
                    "files"
                } else {
                    "open_window"
                };
                (Image::default(), false, SharedString::from(fallback))
            },
            |hit| {
                (
                    rgba_to_image_sized(&hit, row_icon_px),
                    true,
                    SharedString::new(),
                )
            },
        ),
        IconSource::PngPath(p) => rt.icons.get_cached_png_thumb(p).map_or_else(
            || {
                pending.push(PendingIconJob {
                    row_idx: idx,
                    request: IconRequest::PngThumb(p.clone()),
                    expected_id: item_id.to_string(),
                });
                (Image::default(), false, SharedString::from("image"))
            },
            |hit| {
                (
                    rgba_to_image_sized(&hit, row_thumb_px),
                    true,
                    SharedString::new(),
                )
            },
        ),
    }
}

pub(crate) fn rgba_to_image(icon: &RgbaIcon) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &icon.rgba,
        icon.width,
        icon.height,
    ))
}

pub(crate) fn rgba_to_image_sized(icon: &RgbaIcon, max_dim: u32) -> Image {
    if icon.width <= max_dim && icon.height <= max_dim {
        return rgba_to_image(icon);
    }
    let scaled = resample_rgba_lanczos3(icon, max_dim, true);
    rgba_to_image(&scaled)
}

pub(super) fn request_icons(
    rt: &SharedRuntime,
    win_weak: &Weak<AppWindow>,
    expected_gen: u64,
    pending: Vec<PendingIconJob>,
) {
    for PendingIconJob {
        row_idx,
        expected_id,
        request,
    } in pending
    {
        let weak = win_weak.clone();
        let shell = matches!(request, IconRequest::Shell(_));
        let ready = Box::new(move |icon: Option<RgbaIcon>| {
            let Some(icon) = icon else { return };
            let _ = slint::invoke_from_event_loop(move || {
                crate::with_ui_ctx(|rt, ui, _| {
                    if ui.borrow().current_gen != expected_gen {
                        return;
                    }
                    let Some(win) = weak.upgrade() else { return };
                    let model = win.get_results();
                    let Some(mut row) = model.row_data(row_idx) else {
                        return;
                    };
                    if row.id.as_str() != expected_id {
                        return;
                    }
                    let dpr = effective_scale_factor(rt, &win);
                    let compact = rt
                        .settings
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .compact_density;
                    let logical_px = match (shell, compact) {
                        (true, false) => 28.0,
                        (false, true) => 20.0,
                        _ => 24.0,
                    };
                    let row_px = physical_icon_px(logical_px, dpr);
                    let image = rgba_to_image_sized(&icon, row_px);
                    row.icon = image.clone();
                    row.has_icon = true;
                    model.set_row_data(row_idx, row);
                    if ui.borrow().selected_index != row_idx {
                        return;
                    }
                    if shell {
                        win.set_preview_icon(rgba_to_image_sized(
                            &icon,
                            physical_icon_px(48.0, dpr),
                        ));
                        win.set_preview_has_icon(true);
                    }
                    if win.get_action_panel_open() {
                        let target_px = physical_icon_px(28.0, dpr);
                        let target = if target_px == row_px {
                            image
                        } else {
                            rgba_to_image_sized(&icon, target_px)
                        };
                        win.set_action_target_icon(target);
                        win.set_action_target_has_icon(true);
                    }
                });
            });
        });
        match request {
            IconRequest::Shell(key) => rt.icons.request(key, ready),
            IconRequest::PngThumb(path) => rt.icons.request_png_thumb(path, ready),
        }
    }
}
