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

pub(super) enum PendingIconJob {
    Shell {
        row_idx: usize,
        key: String,
        expected_id: String,
    },
    PngThumb {
        row_idx: usize,
        path: PathBuf,
        expected_id: String,
    },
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
                pending.push(PendingIconJob::Shell {
                    row_idx: idx,
                    key: p.clone(),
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
                pending.push(PendingIconJob::PngThumb {
                    row_idx: idx,
                    path: p.clone(),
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
    for job in pending {
        let w_weak = win_weak.clone();
        match job {
            PendingIconJob::Shell {
                row_idx,
                key,
                expected_id,
            } => {
                rt.icons.request(
                    key,
                    Box::new(move |maybe_rgba| {
                        let Some(rgba) = maybe_rgba else { return };
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::with_ui_ctx(|rt_ctx, ui_ctx, _| {
                                if ui_ctx.borrow().current_gen != expected_gen {
                                    return;
                                }
                                let Some(w) = w_weak.upgrade() else { return };
                                let dpr = effective_scale_factor(rt_ctx, &w);
                                let compact = rt_ctx
                                    .settings
                                    .read()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .compact_density;
                                let row_px =
                                    physical_icon_px(if compact { 24.0 } else { 28.0 }, dpr);
                                let row_img = rgba_to_image_sized(&rgba, row_px);
                                let model = w.get_results();
                                if let Some(mut row) = model.row_data(row_idx)
                                    && row.id.as_str() == expected_id
                                {
                                    row.icon = row_img.clone();
                                    row.has_icon = true;
                                    model.set_row_data(row_idx, row);
                                }
                                if ui_ctx.borrow().selected_index == row_idx {
                                    let hero_px = physical_icon_px(48.0, dpr);
                                    w.set_preview_icon(rgba_to_image_sized(&rgba, hero_px));
                                    w.set_preview_has_icon(true);
                                    if w.get_action_panel_open() {
                                        let target_px = physical_icon_px(28.0, dpr);
                                        let target_img = if target_px == row_px {
                                            row_img
                                        } else {
                                            rgba_to_image_sized(&rgba, target_px)
                                        };
                                        w.set_action_target_icon(target_img);
                                        w.set_action_target_has_icon(true);
                                    }
                                }
                            });
                        });
                    }),
                );
            }
            PendingIconJob::PngThumb {
                row_idx,
                path,
                expected_id,
            } => {
                rt.icons.request_png_thumb(
                    path,
                    Box::new(move |maybe_rgba| {
                        let Some(rgba) = maybe_rgba else { return };
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::with_ui_ctx(|rt_ctx, ui_ctx, _| {
                                if ui_ctx.borrow().current_gen != expected_gen {
                                    return;
                                }
                                let Some(w) = w_weak.upgrade() else { return };
                                let dpr = effective_scale_factor(rt_ctx, &w);
                                let compact = rt_ctx
                                    .settings
                                    .read()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .compact_density;
                                let thumb_px =
                                    physical_icon_px(if compact { 20.0 } else { 24.0 }, dpr);
                                let model = w.get_results();
                                if let Some(mut row) = model.row_data(row_idx)
                                    && row.id.as_str() == expected_id
                                {
                                    row.icon = rgba_to_image_sized(&rgba, thumb_px);
                                    row.has_icon = true;
                                    model.set_row_data(row_idx, row);
                                }
                                if ui_ctx.borrow().selected_index == row_idx
                                    && w.get_action_panel_open()
                                {
                                    let target_px = physical_icon_px(28.0, dpr);
                                    w.set_action_target_icon(rgba_to_image_sized(&rgba, target_px));
                                    w.set_action_target_has_icon(true);
                                }
                            });
                        });
                    }),
                );
            }
        }
    }
}
