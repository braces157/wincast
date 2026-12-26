use super::{SharedRuntime, UiState};
use crate::AppWindow;
use crate::core::types::IconSource;
use crate::platform::icons::{RgbaIcon, resample_rgba_lanczos3};
use lru::LruCache;
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, SharedString, Weak};
use std::cell::RefCell;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;

/// A few screens of rows, at roughly 6 KB each.
const SCALED_ICONS: NonZeroUsize = NonZeroUsize::new(64).unwrap();

/// Keeps its source alive, which is what makes the address of the source a safe key.
type ScaledIcon = (Arc<RgbaIcon>, Image);

thread_local! {
    /// Icons at the size they are shown. An icon that is on screen again is the same `Image`, so
    /// Slint can tell that nothing changed.
    static SCALED: RefCell<LruCache<(*const RgbaIcon, u32), ScaledIcon>> =
        RefCell::new(LruCache::new(SCALED_ICONS));
}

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
        IconSource::ShellPath(p) => rt.icons.get_cached(p).map_or_else(
            || {
                pending.push(PendingIconJob {
                    row_idx: idx,
                    request: IconRequest::Shell(p.clone()),
                    expected_id: item_id.to_string(),
                });
                let fallback = if item_id.starts_with("file:") {
                    "file"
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

pub(crate) fn rgba_to_image_sized(icon: &Arc<RgbaIcon>, max_dim: u32) -> Image {
    SCALED.with_borrow_mut(|scaled| {
        scaled
            .get_or_insert((Arc::as_ptr(icon), max_dim), || {
                let image = if icon.width <= max_dim && icon.height <= max_dim {
                    rgba_to_image(icon)
                } else {
                    rgba_to_image(&resample_rgba_lanczos3(icon, max_dim, true))
                };
                (Arc::clone(icon), image)
            })
            .1
            .clone()
    })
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
        let ready = Box::new(move |icon: Option<Arc<RgbaIcon>>| {
            let Some(icon) = icon else { return };
            let _ = slint::invoke_from_event_loop(move || {
                crate::with_ui_ctx(|rt, ui, _| {
                    if ui.borrow().current_gen != expected_gen {
                        return;
                    }
                    if let Some(win) = weak.upgrade() {
                        show_late_icon(rt, ui, &win, row_idx, &expected_id, shell, &icon);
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

/// Shows an icon that was still loading when its row appeared.
pub(super) fn show_late_icon(
    rt: &SharedRuntime,
    ui: &RefCell<UiState>,
    win: &AppWindow,
    row_idx: usize,
    expected_id: &str,
    shell: bool,
    icon: &Arc<RgbaIcon>,
) {
    let model = win.get_results();
    let Some(mut row) = model.row_data(row_idx) else {
        return;
    };
    if row.id.as_str() != expected_id {
        return;
    }
    let dpr = effective_scale_factor(rt, win);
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
    let image = rgba_to_image_sized(icon, row_px);
    row.icon = image.clone();
    row.has_icon = true;
    model.set_row_data(row_idx, row);
    if ui.borrow().selected_index != row_idx {
        return;
    }
    // Details without a place for an icon, such as those of a file, would jump to make room.
    if shell && !win.get_preview_icon_key().is_empty() {
        win.set_preview_icon(rgba_to_image_sized(icon, physical_icon_px(48.0, dpr)));
        win.set_preview_has_icon(true);
    }
    if win.get_action_panel_open() {
        let target_px = physical_icon_px(28.0, dpr);
        let target = if target_px == row_px {
            image
        } else {
            rgba_to_image_sized(icon, target_px)
        };
        win.set_action_target_icon(target);
        win.set_action_target_has_icon(true);
    }
}
