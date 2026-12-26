use super::actions::{PasteTarget, complete_slow_action, is_slow_command};
use super::{
    ClipboardPersistJob, SharedRuntime, UiState, enter_mode, handle_outcome, hide_and_release_ui,
    hide_immediately, quicklink_hotkey_id, show_toast, submit_query, wake_launcher,
};
use crate::AppWindow;
use crate::core::storage::{Storage, expand_snippet};
use crate::core::types::{ExecEnv, ExecOutcome, ViewMode};
use crate::platform::message_loop::{LoopCommand, PlatformEvent};
use crate::platform::paste::{paste_text_to_window, read_clipboard_text};
use crate::platform::window_host::set_dark_mode;
use crate::providers::window_commands::execute_snap_by_id;
use crate::settings_ui::open_settings_view;
use slint::{SharedString, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

pub fn handle_platform_event(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    event: PlatformEvent,
) {
    let Some(win) = win_weak.upgrade() else {
        return;
    };
    match event {
        PlatformEvent::ToggleLauncher => {
            if rt.host.is_logical_open() {
                hide_and_release_ui(rt, ui, &win);
            } else if !rt.host.should_ignore_tray_open() {
                // Skip immediate reopen when an external WM/hotkey trigger stole focus and
                // caused blur-hide right before delivering Wincast_Toggle.
                wake_launcher(rt, ui, &win);
            }
        }
        PlatformEvent::ShowLauncher => wake_launcher(rt, ui, &win),
        PlatformEvent::TrayOpen if !rt.host.should_ignore_tray_open() => {
            wake_launcher(rt, ui, &win);
        }
        PlatformEvent::TrayOpen => {}
        PlatformEvent::TraySettings => {
            open_settings_view(rt, &win);
            if !rt.host.is_logical_open() {
                wake_launcher(rt, ui, &win);
            }
        }
        PlatformEvent::TrayQuit => {
            hide_immediately(rt, &win);
            let g = rt.msg_loop.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = g.as_ref() {
                h.send(LoopCommand::Shutdown);
            }
            let _ = slint::quit_event_loop();
        }
        PlatformEvent::ThemeChanged(sys_dark) => {
            let mode = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .theme_mode;
            let dark = mode.resolve_dark(sys_dark);
            win.set_dark_mode(dark);
            set_dark_mode(rt.host.launcher_hwnd(), dark);
        }
        PlatformEvent::HotkeyError(msg) => {
            let mut st = win.get_settings_state();
            st.hotkey_error = SharedString::from(msg.as_str());
            win.set_settings_state(st);
            if rt.host.is_logical_open() {
                ui.borrow_mut().pending_hotkey_error_toast = None;
                show_toast(ui, win_weak, &win, &msg, true);
            } else {
                ui.borrow_mut().pending_hotkey_error_toast = Some(msg);
            }
        }
        PlatformEvent::ClipboardText {
            text,
            source_app,
            capture_epoch,
            ..
        } => {
            let (allowed, limit) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (
                    s.clipboard_enabled && !s.is_clipboard_app_excluded(source_app.as_deref()),
                    s.clipboard_max_items,
                )
            };
            if allowed {
                rt.clip_tx.enqueue_at_epoch(
                    capture_epoch,
                    ClipboardPersistJob::Text {
                        text,
                        source_app,
                        limit,
                    },
                );
            }
        }
        PlatformEvent::ClipboardImage {
            hash,
            png_bytes,
            width,
            height,
            source_app,
            capture_epoch,
        } => {
            let (allowed, limit, max_image_mb) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (
                    s.clipboard_enabled && !s.is_clipboard_app_excluded(source_app.as_deref()),
                    s.clipboard_max_items,
                    s.clipboard_max_image_mb,
                )
            };
            if allowed {
                rt.clip_tx.enqueue_at_epoch(
                    capture_epoch,
                    ClipboardPersistJob::Image {
                        hash,
                        png_bytes,
                        width,
                        height,
                        source_app,
                        limit,
                        max_image_mb,
                    },
                );
            }
        }
        PlatformEvent::ClipboardFiles {
            hash,
            paths,
            source_app,
            capture_epoch,
        } => {
            let (allowed, limit) = {
                let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
                (
                    s.clipboard_enabled && !s.is_clipboard_app_excluded(source_app.as_deref()),
                    s.clipboard_max_items,
                )
            };
            if allowed && !paths.is_empty() {
                rt.clip_tx.enqueue_at_epoch(
                    capture_epoch,
                    ClipboardPersistJob::Files {
                        hash,
                        paths,
                        source_app,
                        limit,
                    },
                );
            }
        }
        PlatformEvent::HotkeyTriggered { id } => dispatch_custom_hotkey(rt, ui, win_weak, id),
    }
}

pub fn maybe_refresh_clipboard_view(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win: &AppWindow,
) {
    if matches!(ui.borrow().mode, ViewMode::Clipboard)
        && (win.get_is_open() || rt.host.is_logical_open())
    {
        submit_query(rt, ui, win, win.get_query().to_string());
    }
}

fn dispatch_custom_hotkey(
    rt: &Arc<SharedRuntime>,
    ui: &Rc<RefCell<UiState>>,
    win_weak: &Weak<AppWindow>,
    hotkey_id: i32,
) {
    let binding = rt
        .storage
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .list_hotkeys()
        .ok()
        .and_then(|v| v.into_iter().find(|b| b.id == hotkey_id.to_string()));
    let Some(b) = binding else { return };
    match b.target_type.as_str() {
        "app" => {
            let _ = rt
                .apps
                .toggle_or_launch(&b.target_id, rt.host.current_target_monitor());
        }
        "window" => {
            let _ = execute_snap_by_id(&b.target_id, rt.host.snapshot_previous_window());
        }
        "command" => {
            let mode = match b.target_id.as_str() {
                "mode:clipboard" => Some(ViewMode::Clipboard),
                "mode:files" => Some(ViewMode::Files),
                "mode:window_mgr" => Some(ViewMode::WindowManager),
                "mode:kill_process" => Some(ViewMode::KillProcess),
                "mode:smart_paste" => Some(ViewMode::SmartPaste),
                "mode:snippets" => Some(ViewMode::Snippets),
                "mode:quicklinks" => Some(ViewMode::Quicklinks),
                "mode:plugins" => Some(crate::plugins::browse_mode()),
                "mode:ai_chat" => Some(ViewMode::AiChat),
                _ => None,
            };
            if let Some(m) = mode {
                if let Some(win) = win_weak.upgrade() {
                    enter_mode(rt, ui, &win, m, String::new());
                    if !rt.host.is_logical_open() {
                        wake_launcher(rt, ui, &win);
                    }
                }
            } else if is_slow_command("system_commands", &b.target_id) {
                let rt_bg = Arc::clone(rt);
                let target_id = b.target_id.clone();
                let prev_hwnd = rt.host.snapshot_previous_window();
                let target = PasteTarget::new(ui, prev_hwnd);
                let monitor = rt.host.current_target_monitor();
                let _ = std::thread::Builder::new()
                    .name("wincast-hotkey-cmd".to_string())
                    .spawn(move || {
                        let env = ExecEnv::new(
                            prev_hwnd,
                            Arc::clone(&rt_bg.storage),
                            Storage::data_dir(),
                        )
                        .with_target_monitor(monitor);
                        let res = rt_bg
                            .engine
                            .execute("system_commands", &target_id, "run", &env);
                        if let Ok(outcome) = res {
                            let _ = slint::invoke_from_event_loop(move || {
                                crate::with_ui_ctx(|rt, ui, weak| {
                                    if let Some(win) = weak.upgrade() {
                                        complete_slow_action(rt, ui, weak, &win, target, outcome);
                                    }
                                });
                            });
                        }
                    });
            } else {
                let env = ExecEnv::new(
                    rt.host.snapshot_previous_window(),
                    Arc::clone(&rt.storage),
                    Storage::data_dir(),
                )
                .with_target_monitor(rt.host.current_target_monitor());
                if let Ok(outcome) = rt
                    .engine
                    .execute("system_commands", &b.target_id, "run", &env)
                    && let Some(win) = win_weak.upgrade()
                {
                    handle_outcome(rt, ui, win_weak, &win, outcome);
                }
            }
        }
        "plugin" => {
            let Some(win) = win_weak.upgrade() else {
                return;
            };
            let env = ExecEnv::new(
                rt.host.snapshot_previous_window(),
                Arc::clone(&rt.storage),
                Storage::data_dir(),
            )
            .with_target_monitor(rt.host.current_target_monitor());
            if let Ok(outcome) =
                rt.engine
                    .execute(crate::plugins::PROVIDER_ID, &b.target_id, "", &env)
            {
                let opens_view = matches!(outcome, ExecOutcome::SwitchMode(_));
                handle_outcome(rt, ui, win_weak, &win, outcome);
                if opens_view && !rt.host.is_logical_open() {
                    wake_launcher(rt, ui, &win);
                }
            }
        }
        "snippet" => {
            let body = rt
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .list_snippets()
                .ok()
                .and_then(|v| v.into_iter().find(|sn| sn.id == b.target_id))
                .map(|sn| sn.body);
            if let Some(body) = body {
                let clip = body
                    .contains("{clipboard}")
                    .then(read_clipboard_text)
                    .flatten();
                let _ = paste_text_to_window(
                    &expand_snippet(&body, clip.as_deref()),
                    rt.host.snapshot_previous_window(),
                );
            }
        }
        "quicklink" => {
            let env = ExecEnv::new(
                rt.host.snapshot_previous_window(),
                Arc::clone(&rt.storage),
                Storage::data_dir(),
            )
            .with_target_monitor(rt.host.current_target_monitor());
            let _ = rt.engine.execute(
                "quicklinks",
                &quicklink_hotkey_id(&b.target_id),
                "open",
                &env,
            );
        }
        _ => {}
    }
}
