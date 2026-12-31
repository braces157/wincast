#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod app_state;
pub mod core;
pub mod extensions;
pub mod indexer;
pub mod inspector;
pub mod platform;
pub mod plugins;
pub mod providers;
pub mod settings_ui;
pub mod ui_bridge;

#[path = "main/callbacks.rs"]
mod callbacks;
#[path = "main/runtime.rs"]
mod runtime;
#[cfg(all(test, feature = "software-renderer"))]
#[path = "main/timing_report.rs"]
mod timing_report;
#[cfg(all(test, feature = "software-renderer"))]
#[path = "main/visual_snapshots.rs"]
mod visual_snapshots;
#[path = "main/window.rs"]
mod window;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, Weak};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

use crate::app_state::{SharedRuntime, UiState, apply_query_response, handle_platform_event};
use crate::core::engine::QueryWorker;
use crate::core::settings::AppSettings;
use crate::core::storage::Storage;
use crate::platform::message_loop::{
    ExistingInstanceAction, LoopCommand, MessageLoopHandle, signal_existing_instance,
};
use crate::platform::window_host::system_uses_dark_mode;
use crate::settings_ui::{
    apply_settings_to_runtime, build_ui_settings_state, register_saved_global_hotkeys,
    wire_settings_callbacks,
};

#[allow(clippy::todo)]
mod slint_generated {
    slint::include_modules!();
}
pub use slint_generated::*;

type UiContext = (Arc<SharedRuntime>, Rc<RefCell<UiState>>, Weak<AppWindow>);

thread_local! {
    static UI_CTX: RefCell<Option<UiContext>> = const { RefCell::new(None) };
}

struct SingleInstanceGuard(HANDLE);

impl SingleInstanceGuard {
    fn acquire(wait_for_existing: bool) -> anyhow::Result<Option<Self>> {
        let wide = crate::core::to_wide_null(&single_instance_mutex_name());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            match unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) } {
                Ok(handle) => {
                    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
                        return Ok(Some(Self(handle)));
                    }
                    let _ = unsafe { CloseHandle(handle) };
                }
                // An elevated instance owns the mutex with an Admin DACL; a Medium-IL
                // process receives ERROR_ACCESS_DENIED instead of ERROR_ALREADY_EXISTS.
                Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => {}
                Err(err) => return Err(err.into()),
            }
            if !wait_for_existing || std::time::Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

fn single_instance_mutex_name() -> String {
    if let Some(custom) = std::env::var_os("WINCAST_DATA_DIR")
        && !custom.is_empty()
    {
        let digest = blake3::hash(custom.to_string_lossy().as_bytes()).to_hex();
        return format!("Local\\Wincast_SingleInstance_{}", &digest[..12]);
    }
    "Local\\Wincast_SingleInstance".to_string()
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

pub(crate) fn with_ui_ctx(
    f: impl FnOnce(&Arc<SharedRuntime>, &Rc<RefCell<UiState>>, &Weak<AppWindow>),
) {
    UI_CTX.with(|cell| {
        if let Some((rt, ui, weak)) = cell.borrow().as_ref() {
            f(rt, ui, weak);
        }
    });
}

fn main() -> anyhow::Result<()> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let has_flag = |flag: &str| args.iter().any(|a| a == flag);
    if has_flag(platform::icons::HELPER_FLAG) {
        return platform::icons::run_icon_helper();
    }
    if has_flag(platform::message_loop::HOTKEY_HELPER_FLAG) {
        return platform::message_loop::run_hotkey_helper();
    }
    if has_flag("--ntfs-service") {
        return crate::indexer::service::run_windows_service_dispatcher();
    }
    if has_flag("--ntfs-server") {
        return crate::indexer::service::run_foreground_ntfs_server();
    }
    if has_flag("--install-ntfs-service") {
        return crate::indexer::service::install_and_start_service();
    }
    if has_flag("--uninstall-ntfs-service") {
        return crate::indexer::service::uninstall_service();
    }
    if has_flag("--install-elevated-startup") {
        let exe = std::env::current_exe()?;
        return platform::startup::install_elevated_startup_task(&exe);
    }
    if has_flag("--uninstall-elevated-startup") {
        return platform::startup::remove_elevated_startup_task();
    }

    let replace_existing = has_flag("--replace-existing");
    let Some(_instance_guard) = SingleInstanceGuard::acquire(replace_existing)? else {
        let action = if has_flag("--toggle") {
            ExistingInstanceAction::Toggle
        } else {
            ExistingInstanceAction::Show
        };
        let _ = signal_existing_instance(action);
        return Ok(());
    };

    if has_flag("--sync-elevated-startup")
        && platform::startup::is_current_process_elevated()
        && let Ok(exe) = std::env::current_exe()
        && let Err(err) = platform::startup::install_elevated_startup_task(&exe)
    {
        eprintln!("Elevated startup task sync failed: {err}");
    }

    let start_hidden = has_flag("--background") || has_flag("--minimized");

    window::select_backend();

    let storage = Storage::open_default()?;
    let rt = runtime::build_runtime(storage);
    let ui = Rc::new(RefCell::new(UiState::new()));

    let app = crate::ui_bridge::create_window()?;
    let initial_settings = rt.settings_snapshot();
    let sys_dark = system_uses_dark_mode();
    apply_settings_to_runtime(&rt, &app, &initial_settings, sys_dark);
    runtime::spawn_clipboard_cleanup(&rt, &initial_settings);
    app.set_settings_state(build_ui_settings_state(&rt, ""));

    UI_CTX.with(|cell| {
        *cell.borrow_mut() = Some((Arc::clone(&rt), Rc::clone(&ui), app.as_weak()));
    });

    let worker = QueryWorker::spawn(Arc::clone(&rt.engine), move |resp| {
        let _ = slint::invoke_from_event_loop(move || {
            with_ui_ctx(|rt, ui, weak| apply_query_response(rt, ui, weak, resp));
        });
    });
    *rt.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);

    callbacks::wire_callbacks(&app, &rt, &ui);
    wire_settings_callbacks(&app, &rt, &ui);
    window::wire_window_events(&app, &rt, &ui);

    let msg_handle =
        MessageLoopHandle::start_with_clear_epoch(rt.clip_tx.clear_epoch(), move |evt| {
            let _ = slint::invoke_from_event_loop(move || {
                with_ui_ctx(|rt, ui, weak| handle_platform_event(rt, ui, weak, evt));
            });
        })?;
    apply_initial_loop_settings(&initial_settings, &rt, &msg_handle);
    *rt.msg_loop.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg_handle);

    window::show_launcher(&app, &rt, start_hidden)?;

    let loop_res = slint::run_event_loop_until_quit();
    rt.file_index.shutdown();
    rt.ext_host.shutdown_all();
    {
        let mut guard = rt.msg_loop.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = guard.take() {
            h.shutdown();
        }
    }
    UI_CTX.with(|cell| {
        *cell.borrow_mut() = None;
    });
    loop_res?;
    Ok(())
}

fn apply_initial_loop_settings(
    settings: &AppSettings,
    rt: &Arc<SharedRuntime>,
    msg_loop: &MessageLoopHandle,
) {
    msg_loop.send(LoopCommand::SetClipboardPaused(!settings.clipboard_enabled));
    msg_loop.send(LoopCommand::UpdateToggleHotkey {
        modifiers: settings.hotkey_modifiers,
        vk: settings.hotkey_vk,
        label: settings.hotkey_label.clone(),
    });
    register_saved_global_hotkeys(rt, msg_loop);
}
