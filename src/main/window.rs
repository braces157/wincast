use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::winit_030::winit::dpi::PhysicalPosition;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{BackendSelector, ComponentHandle};

use crate::app_state::{
    SharedRuntime, UiState, hide_and_release_ui, hide_immediately, wake_launcher,
};
use crate::platform::window_host::{configure_window, set_backdrop_mode, system_uses_dark_mode};
use crate::{AppWindow, with_ui_ctx};

pub(super) fn select_backend() {
    let _ = BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(move |attrs| {
            attrs
                .with_transparent(true)
                .with_decorations(false)
                .with_resizable(false)
                .with_visible(false)
                .with_skip_taskbar(true)
                .with_position(PhysicalPosition::new(-32_000, -32_000))
        })
        .select();
}

pub(super) fn show_launcher(
    app: &AppWindow,
    rt: &SharedRuntime,
    start_hidden: bool,
) -> Result<(), slint::PlatformError> {
    app.show()?;
    bind_native_hwnd(app.window(), rt);
    if start_hidden {
        rt.host.hide_launcher();
    }

    let _ = slint::invoke_from_event_loop(move || {
        with_ui_ctx(|rt, ui, weak| {
            let Some(win) = weak.upgrade() else { return };
            bind_native_hwnd(win.window(), rt);
            if start_hidden {
                hide_immediately(rt, &win);
            } else {
                wake_launcher(rt, ui, &win);
            }
        });
    });
    Ok(())
}

pub(super) fn wire_window_events(
    app: &AppWindow,
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
) {
    let host = Arc::clone(&rt.host);
    let rt_blur = Arc::clone(rt);
    let ui_blur = Rc::clone(ui);
    let weak = app.as_weak();
    app.window().on_winit_window_event(move |slint_win, event| {
        bind_native_hwnd(slint_win, &rt_blur);
        if matches!(event, WindowEvent::RedrawRequested) && host.take_pending_uncloak() {
            let host_uncloak = Arc::clone(&host);
            let _ = slint::invoke_from_event_loop(move || {
                host_uncloak.uncloak_if_open();
            });
        }
        if let WindowEvent::ScaleFactorChanged { scale_factor, .. } = event {
            host.set_current_dpi((*scale_factor * 96.0).round() as u32);
            // winit answers by scaling a size that was already meant for this monitor.
            let host = Arc::clone(&host);
            let _ = slint::invoke_from_event_loop(move || host.place_on_current_monitor());
        }
        if matches!(event, WindowEvent::Focused(true)) {
            host.mark_focused();
        }
        if matches!(event, WindowEvent::Focused(false)) && host.should_hide_on_blur() {
            let settings_open = weak.upgrade().is_some_and(|w| w.get_settings_open());
            if !settings_open {
                host.mark_blur_hide();
                if let Some(win) = weak.upgrade() {
                    hide_and_release_ui(&rt_blur, &ui_blur, &win);
                } else {
                    host.hide_launcher();
                }
            }
        }
        EventResult::Propagate
    });

    let rt_close = Arc::clone(rt);
    let ui_close = Rc::clone(ui);
    let weak_close = app.as_weak();
    app.window().on_close_requested(move || {
        if let Some(win) = weak_close.upgrade() {
            hide_and_release_ui(&rt_close, &ui_close, &win);
        } else {
            rt_close.host.hide_launcher();
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
}

fn bind_native_hwnd(window: &slint::Window, rt: &SharedRuntime) {
    if rt.host.launcher_hwnd() != 0 {
        return;
    }
    let hwnd = window.with_winit_window(hwnd_from_winit).unwrap_or(0);
    if hwnd == 0 {
        return;
    }
    let (theme, opacity) = {
        let settings = rt.settings.read().unwrap_or_else(|e| e.into_inner());
        (settings.theme_mode, settings.surface_opacity)
    };
    configure_window(hwnd, theme.resolve_dark(system_uses_dark_mode()));
    set_backdrop_mode(hwnd, opacity.to_backdrop_mode());
    rt.host.set_launcher_hwnd(hwnd);
    rt.host.set_cloaked(true);
    rt.open_windows.set_launcher_hwnd(hwnd);
}

fn hwnd_from_winit(winit_win: &slint::winit_030::winit::window::Window) -> isize {
    winit_win
        .window_handle()
        .ok()
        .and_then(|h| match h.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        })
        .unwrap_or(0)
}
