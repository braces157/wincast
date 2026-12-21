use super::PlatformEvent;
use crate::platform::window_host::system_uses_dark_mode;
use anyhow::{Result, anyhow};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub(super) fn init_tray(on_event: Arc<dyn Fn(PlatformEvent) + Send + Sync>) -> Option<TrayIcon> {
    let menu = Menu::new();
    let _ = menu.append(&MenuItem::with_id("open", "Open Wincast", true, None));
    let _ = menu.append(&MenuItem::with_id("settings", "Settings...", true, None));
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&MenuItem::with_id("quit", "Quit", true, None));

    let click_cb = Arc::clone(&on_event);
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            click_cb(PlatformEvent::TrayOpen);
        }
    }));
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        match event.id().as_ref() {
            "open" => on_event(PlatformEvent::TrayOpen),
            "settings" => on_event(PlatformEvent::TraySettings),
            "quit" => on_event(PlatformEvent::TrayQuit),
            _ => {}
        }
    })));
    TrayIconBuilder::new()
        .with_tooltip("Wincast")
        .with_icon(build_tray_icon().ok()?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .ok()
}

fn build_tray_icon() -> Result<Icon> {
    let res_id = if system_uses_dark_mode() { 2 } else { 3 };
    Icon::from_resource(res_id, Some((32, 32)))
        .or_else(|_| Icon::from_resource(1, Some((32, 32))))
        .map_err(|e| anyhow!("tray icon resource {res_id} error: {e}"))
}
