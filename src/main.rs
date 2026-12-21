#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod app_state;
pub mod core;
pub mod extensions;
pub mod indexer;
pub mod inspector;
pub mod platform;
pub mod providers;
pub mod settings_ui;
pub mod ui_bridge;

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use slint::winit_030::winit::dpi::PhysicalPosition;
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{BackendSelector, ComponentHandle, Weak};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

use crate::app_state::{
    SharedRuntime, UiState, apply_query_response, enter_mode, execute_selected_action,
    filter_actions, handle_back, handle_copy_preview, handle_cycle_file_filter,
    handle_dispatch_key_chord, handle_escape, handle_platform_event, handle_pop_folder_scope,
    handle_query_changed, handle_tab, handle_trigger_action_shortcut, hide_and_release_ui,
    hide_immediately, is_simple_collapsed, spawn_clipboard_persist_worker, sync_selection_ui,
    wake_launcher,
};
use crate::core::engine::{QueryWorker, SearchEngine};
use crate::core::settings::AppSettings;
use crate::core::storage::Storage;
use crate::core::types::{SearchPrefs, ViewMode};
use crate::extensions::ai_chat::AiChatProvider;
use crate::extensions::host::ExtensionHost;
use crate::extensions::script_commands::ScriptCommandsProvider;
use crate::indexer::FileIndexManager;
use crate::platform::icons::IconLoader;
use crate::platform::message_loop::{
    ExistingInstanceAction, LoopCommand, MessageLoopHandle, signal_existing_instance,
};
use crate::platform::startup::is_launch_at_startup_enabled;
use crate::platform::window_host::{
    WindowHost, configure_window, set_backdrop_mode, system_uses_dark_mode,
};
use crate::providers::Provider;
use crate::providers::apps::AppsProvider;
use crate::providers::calculator::CalculatorProvider;
use crate::providers::clipboard::ClipboardProvider;
use crate::providers::files_search::FilesSearchProvider;
use crate::providers::kill_process::KillProcessProvider;
use crate::providers::quicklinks::QuicklinksSnippetsProvider;
use crate::providers::smart_paste::SmartPasteProvider;
use crate::providers::system_commands::SystemCommandsProvider;
use crate::providers::utilities::UtilitiesProvider;
use crate::providers::window_commands::WindowCommandsProvider;
use crate::providers::windows_open::OpenWindowsProvider;
use crate::settings_ui::{
    ai_config_from_settings, apply_settings_to_runtime, build_ui_settings_state, open_settings_tab,
    register_saved_global_hotkeys, wire_settings_callbacks,
};
use crate::ui_bridge::{
    handle_ai_clear_answer, handle_ai_copy_answer, handle_ai_paste_answer, handle_ai_regenerate,
    handle_clipboard_filter_selected, handle_cycle_clipboard_filter, handle_launch_dock_item,
    handle_preview_chip_clicked, handle_reorder_dock_item,
};

fn build_runtime(mut storage: Storage) -> Arc<SharedRuntime> {
    let data_dir = Storage::data_dir();
    let mut settings = AppSettings::load(&storage);
    settings.launch_at_startup = is_launch_at_startup_enabled();
    let _ = storage.set_clipboard_limit(settings.clipboard_max_items);

    let custom_roots: Vec<PathBuf> = settings.indexed_roots.iter().map(PathBuf::from).collect();
    let file_index = Arc::new(FileIndexManager::start_configured(
        data_dir.join("file_index.bin"),
        custom_roots,
        settings.excluded_dirs.clone(),
    ));

    let storage = Arc::new(Mutex::new(storage));
    let apps = Arc::new(AppsProvider::new());
    let open_windows = Arc::new(OpenWindowsProvider::new());
    let rebuild_files_cb: Arc<dyn Fn() + Send + Sync> = {
        let idx = Arc::clone(&file_index);
        Arc::new(move || idx.trigger_rebuild())
    };
    let ntfs_status_cb: Arc<dyn Fn() -> bool + Send + Sync> = {
        let idx = Arc::clone(&file_index);
        Arc::new(move || idx.is_ntfs_active_cached())
    };

    let ai_config = Arc::new(RwLock::new(ai_config_from_settings(&settings)));
    let providers: Vec<Arc<dyn Provider>> = vec![
        Arc::new(CalculatorProvider::new(Arc::clone(&storage))),
        Arc::new(UtilitiesProvider::new()),
        apps.clone(),
        open_windows.clone(),
        Arc::new(WindowCommandsProvider::new()),
        Arc::new(KillProcessProvider::new()),
        Arc::new(QuicklinksSnippetsProvider::new(Arc::clone(&storage))),
        Arc::new(ClipboardProvider::new(Arc::clone(&storage))),
        Arc::new(FilesSearchProvider::new(Arc::clone(&file_index))),
        Arc::new(
            SystemCommandsProvider::new(Some(apps.refresh_handle()), Some(rebuild_files_cb))
                .with_ntfs_status(ntfs_status_cb),
        ),
        Arc::new(ScriptCommandsProvider::new(Vec::new())),
        Arc::new(SmartPasteProvider::new(Arc::clone(&ai_config))),
        Arc::new(AiChatProvider::new_shared(Arc::clone(&ai_config))),
    ];

    let engine = Arc::new(SearchEngine::new(providers, Arc::clone(&storage)));
    let disabled_set: HashSet<String> = settings.disabled_providers.iter().cloned().collect();
    engine.set_prefs(SearchPrefs {
        root_include_files: settings.root_include_files,
        root_max_files: settings.root_max_files,
        disabled_providers: disabled_set,
        enable_live_currency_rates: settings.enable_live_currency_rates,
        clipboard_enabled: settings.clipboard_enabled,
        favorites: settings.favorites.clone(),
        aliases: settings.aliases.clone(),
        ..SearchPrefs::default()
    });

    let host = Arc::new(WindowHost::new(0));
    let (w, h, anchor_h) = settings.target_geometry(true, true, false, false);
    host.set_launcher_geometry(w, h, anchor_h);
    host.set_monitor_target(settings.monitor_preference.to_monitor_target());

    let clip_tx = spawn_clipboard_persist_worker(Arc::clone(&storage), data_dir.clone());

    Arc::new(SharedRuntime {
        storage,
        settings: RwLock::new(settings),
        engine,
        host,
        icons: Arc::new(IconLoader::start(data_dir.join("icons"))),
        apps,
        open_windows,
        file_index,
        ext_host: Arc::new(ExtensionHost::default()),
        ai_config,
        ai_stream: Mutex::new(None),
        ai_stream_gen: AtomicU64::new(0),
        clip_tx,
        msg_loop: Mutex::new(None),
        worker: Mutex::new(None),
    })
}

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
    fn acquire() -> anyhow::Result<Option<Self>> {
        let name = single_instance_mutex_name();
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            let _ = unsafe { CloseHandle(handle) };
            return Ok(None);
        }
        Ok(Some(Self(handle)))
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

    let cli_toggle = has_flag("--toggle");
    let _cli_show = has_flag("--show");

    let Some(_instance_guard) = SingleInstanceGuard::acquire()? else {
        let action = if cli_toggle {
            ExistingInstanceAction::Toggle
        } else {
            ExistingInstanceAction::Show
        };
        let _ = signal_existing_instance(action);
        return Ok(());
    };

    let start_hidden = has_flag("--background") || has_flag("--minimized");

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

    let storage = Storage::open_default()?;
    let rt = build_runtime(storage);
    {
        let storage_cleanup = Arc::clone(&rt.storage);
        let clip_dir = Storage::data_dir().join("clipboard");
        let (retention_days, max_image_mb) = {
            let s = rt.settings.read().unwrap_or_else(|e| e.into_inner());
            (s.clipboard_retention_days, s.clipboard_max_image_mb)
        };
        let _ = std::thread::Builder::new()
            .name("wincast-clip-cleanup".to_string())
            .spawn(move || {
                let mut to_delete = Vec::new();
                let mut pruned_any = false;
                if let Ok(storage) = storage_cleanup.lock() {
                    if let Ok(pruned) = storage.prune_expired_clipboard(retention_days) {
                        pruned_any |= !pruned.is_empty();
                        to_delete.extend(pruned);
                    }
                    let max_bytes = u64::from(max_image_mb) * 1024 * 1024;
                    if let Ok(pruned) = storage.prune_clipboard_images_to_budget(max_bytes) {
                        pruned_any |= !pruned.is_empty();
                        to_delete.extend(pruned);
                    }
                }
                if !to_delete.is_empty() {
                    crate::core::cleanup_files(&to_delete);
                }
                if let Ok(storage) = storage_cleanup.lock()
                    && let Ok(orphans) = storage.cleanup_orphaned_clipboard_images_older_than(
                        &clip_dir,
                        Duration::from_secs(60),
                    )
                {
                    pruned_any |= orphans > 0;
                }
                let wal_large = std::fs::metadata(Storage::data_dir().join("wincast.db-wal"))
                    .map(|m| m.len() > 2 * 1024 * 1024)
                    .unwrap_or(false);
                if (pruned_any || wal_large)
                    && let Ok(storage) = storage_cleanup.lock()
                {
                    let _ = storage.reclaim_space();
                }
            });
    }
    let ui = Rc::new(RefCell::new(UiState::new()));

    let app = AppWindow::new()?;
    let initial_settings = rt
        .settings
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let sys_dark = system_uses_dark_mode();
    let dark = initial_settings.theme_mode.resolve_dark(sys_dark);
    apply_settings_to_runtime(&rt, &app, &initial_settings, sys_dark);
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

    wire_callbacks(&app, &rt, &ui);
    wire_settings_callbacks(&app, &rt, &ui);
    wire_blur_handler(&app, &rt, &ui);

    let msg_handle = MessageLoopHandle::start(move |evt| {
        let _ = slint::invoke_from_event_loop(move || {
            with_ui_ctx(|rt, ui, weak| handle_platform_event(rt, ui, weak, evt));
        });
    })?;
    apply_initial_loop_settings(&initial_settings, &rt, &msg_handle);
    register_saved_global_hotkeys(&rt, &msg_handle);
    *rt.msg_loop.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg_handle);

    app.show()?;
    bind_native_hwnd(&app, &rt, dark);
    if start_hidden {
        rt.host.hide_launcher();
    }

    let _ = slint::invoke_from_event_loop(move || {
        with_ui_ctx(|rt, ui, weak| {
            let Some(win) = weak.upgrade() else { return };
            let cur_dark = rt
                .settings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .theme_mode
                .resolve_dark(system_uses_dark_mode());
            bind_native_hwnd(&win, rt, cur_dark);
            if start_hidden {
                hide_immediately(rt, &win);
            } else {
                wake_launcher(rt, ui, &win);
            }
        });
    });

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

fn wire_callbacks(app: &AppWindow, rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>) {
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_query_changed(move |text| {
            if let Some(win) = w.upgrade() {
                handle_query_changed(&rt, &ui, &win, text.to_string());
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_select_index(move |idx| {
            if let Some(win) = w.upgrade() {
                ui.borrow_mut().selected_index = idx.max(0) as usize;
                sync_selection_ui(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_activate_selected(move || execute_selected_action(&rt, &ui, &w, None));
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_execute_action(move |action_id| {
            execute_selected_action(&rt, &ui, &w, Some(action_id.to_string()));
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_toggle_action_panel(move || {
            if let Some(win) = w.upgrade() {
                if is_simple_collapsed(&rt, &win) {
                    return;
                }
                let open = !win.get_action_panel_open();
                win.set_action_panel_open(open);
                if open {
                    win.set_action_filter(slint::SharedString::new());
                    filter_actions(&ui, &win, "");
                } else {
                    win.invoke_focus_input();
                }
            }
        });
    }
    {
        let (ui, w) = (Rc::clone(ui), app.as_weak());
        app.on_action_filter_changed(move |text| {
            if let Some(win) = w.upgrade() {
                filter_actions(&ui, &win, text.as_str());
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_escape_pressed(move || {
            if let Some(win) = w.upgrade() {
                handle_escape(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_back_clicked(move || {
            if let Some(win) = w.upgrade() {
                handle_back(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_pop_folder_scope(move || {
            if let Some(win) = w.upgrade() {
                handle_pop_folder_scope(&rt, &ui, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_tab_pressed(move || {
            if let Some(win) = w.upgrade() {
                handle_tab(&rt, &ui, &w, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_cycle_file_filter(move || {
            if let Some(win) = w.upgrade() {
                handle_cycle_file_filter(&rt, &ui, &win);
            }
        });
    }
    {
        let (ui, w) = (Rc::clone(ui), app.as_weak());
        app.on_copy_preview_clicked(move || {
            if let Some(win) = w.upgrade() {
                handle_copy_preview(&ui, &w, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_fallback_search_files(move || {
            if let Some(win) = w.upgrade() {
                let q = win.get_query().to_string();
                enter_mode(&rt, &ui, &win, ViewMode::Files, q);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_fallback_ask_ai(move || {
            if let Some(win) = w.upgrade() {
                let q = win.get_query().to_string();
                enter_mode(&rt, &ui, &win, ViewMode::AiChat, q);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_trigger_action_shortcut(move |chord| {
            handle_trigger_action_shortcut(&rt, &ui, &w, chord.as_str());
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_dispatch_key_chord(move |chord| {
            handle_dispatch_key_chord(&rt, &ui, &w, chord.as_str())
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_clipboard_filter_selected(move |idx| {
            if let Some(win) = w.upgrade() {
                handle_clipboard_filter_selected(&rt, &ui, &win, idx);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_cycle_clipboard_filter(move |forward| {
            if let Some(win) = w.upgrade() {
                handle_cycle_clipboard_filter(&rt, &ui, &win, forward);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_preview_chip_clicked(move |kind, payload| {
            if let Some(win) = w.upgrade() {
                handle_preview_chip_clicked(&rt, &ui, &w, &win, kind.as_str(), payload.as_str());
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_launch_dock_item(move |idx| {
            if idx >= 0 {
                handle_launch_dock_item(&rt, &ui, &w, idx as usize);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_reorder_dock_item(move |from_idx, to_idx| {
            if from_idx >= 0 && to_idx >= 0 {
                handle_reorder_dock_item(&rt, &ui, &w, from_idx as usize, to_idx as usize);
            }
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_customize_favorites(move || {
            if let Some(win) = w.upgrade() {
                open_settings_tab(&rt, &win, 2);
            }
        });
    }
    {
        let (ui, w) = (Rc::clone(ui), app.as_weak());
        app.on_ai_copy_answer(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_copy_answer(&ui, &w, &win);
            }
        });
    }
    {
        let (rt, ui, w) = (Arc::clone(rt), Rc::clone(ui), app.as_weak());
        app.on_ai_paste_answer(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_paste_answer(&rt, &ui, &w, &win);
            }
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_ai_regenerate(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_regenerate(&rt, &w, &win);
            }
        });
    }
    {
        let (rt, w) = (Arc::clone(rt), app.as_weak());
        app.on_ai_clear_answer(move || {
            if let Some(win) = w.upgrade() {
                handle_ai_clear_answer(&rt, &win);
            }
        });
    }
    {
        let w = app.as_weak();
        app.on_focus_search_input(move || {
            if let Some(win) = w.upgrade() {
                win.invoke_focus_input();
            }
        });
    }
}

fn wire_blur_handler(app: &AppWindow, rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>) {
    let host = Arc::clone(&rt.host);
    let rt_blur = Arc::clone(rt);
    let ui_blur = Rc::clone(ui);
    let weak = app.as_weak();
    app.window().on_winit_window_event(move |slint_win, event| {
        if host.launcher_hwnd() == 0 {
            let hwnd = slint_win.with_winit_window(hwnd_from_winit).unwrap_or(0);
            if hwnd != 0 {
                let settings = rt_blur
                    .settings
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let dark = settings.theme_mode.resolve_dark(system_uses_dark_mode());
                configure_window(hwnd, dark);
                set_backdrop_mode(hwnd, settings.surface_opacity.to_backdrop_mode());
                host.set_launcher_hwnd(hwnd);
                host.set_cloaked(true);
                rt_blur.open_windows.set_launcher_hwnd(hwnd);
            }
        }
        if matches!(event, WindowEvent::RedrawRequested) && host.take_pending_uncloak() {
            let host_uncloak = Arc::clone(&host);
            let _ = slint::invoke_from_event_loop(move || {
                host_uncloak.uncloak_if_open();
            });
        }
        if let WindowEvent::ScaleFactorChanged { scale_factor, .. } = event {
            host.set_current_dpi((*scale_factor * 96.0).round() as u32);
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

fn bind_native_hwnd(app: &AppWindow, rt: &Arc<SharedRuntime>, dark: bool) {
    if rt.host.launcher_hwnd() != 0 {
        return;
    }
    let hwnd = extract_hwnd(app);
    if hwnd != 0 {
        configure_window(hwnd, dark);
        let opacity = rt
            .settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .surface_opacity
            .to_backdrop_mode();
        set_backdrop_mode(hwnd, opacity);
        rt.host.set_launcher_hwnd(hwnd);
        rt.host.set_cloaked(true);
        rt.open_windows.set_launcher_hwnd(hwnd);
    }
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

fn extract_hwnd(app: &AppWindow) -> isize {
    app.window().with_winit_window(hwnd_from_winit).unwrap_or(0)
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
    let storage = rt.storage.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(hotkeys) = storage.list_hotkeys() {
        for hk in hotkeys {
            if let Ok(id) = hk.id.parse::<i32>() {
                msg_loop.send(LoopCommand::RegisterHotkey {
                    id,
                    modifiers: hk.modifiers,
                    vk: hk.vk,
                });
            }
        }
    }
}

#[cfg(test)]
mod visual_snapshots {
    use super::*;
    use std::cell::Cell;
    use std::fs::File;
    use std::io::BufWriter;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use slint::platform::software_renderer::{
        MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
    };
    use slint::platform::{Platform, WindowAdapter, WindowEvent as SlintWindowEvent};
    use slint::{Model, PhysicalSize, SharedString};

    use crate::core::engine::QueryResponse;
    use crate::core::settings::ThemeMode;
    use crate::settings_ui::{close_settings_view, open_settings_view};

    struct SnapshotPlatform {
        window: Rc<MinimalSoftwareWindow>,
        clock_ms: Rc<Cell<u64>>,
    }

    impl Platform for SnapshotPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.window.clone())
        }

        fn duration_since_start(&self) -> Duration {
            Duration::from_millis(self.clock_ms.get())
        }
    }

    fn save_composited_png(
        path: &Path,
        width: usize,
        height: usize,
        pixels: &[PremultipliedRgbaColor],
        bg: [u8; 3],
    ) {
        let mut rgba = Vec::with_capacity(width * height * 4);
        for px in pixels {
            let inv_a = 255u16.saturating_sub(u16::from(px.alpha));
            let r = px
                .red
                .saturating_add(((u16::from(bg[0]) * inv_a + 127) / 255) as u8);
            let g = px
                .green
                .saturating_add(((u16::from(bg[1]) * inv_a + 127) / 255) as u8);
            let b = px
                .blue
                .saturating_add(((u16::from(bg[2]) * inv_a + 127) / 255) as u8);
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        let file = File::create(path).expect("create snapshot png");
        let mut encoder = png::Encoder::new(BufWriter::new(file), width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("write png header");
        writer.write_image_data(&rgba).expect("write png pixels");
    }

    fn render_shot(
        sw: &Rc<MinimalSoftwareWindow>,
        clock_ms: &Rc<Cell<u64>>,
        out_path: &Path,
        bg: [u8; 3],
    ) {
        for _ in 0..4 {
            clock_ms.set(clock_ms.get() + 120);
            slint::platform::update_timers_and_animations();
        }
        sw.request_redraw();
        let size = sw.size();
        let (w, h) = (size.width as usize, size.height as usize);
        let mut buf = vec![PremultipliedRgbaColor::default(); w * h];
        sw.draw_if_needed(|renderer| {
            renderer.render(&mut buf, w);
        });
        save_composited_png(out_path, w, h, &buf, bg);
    }

    fn run_sync_query(
        rt: &Arc<SharedRuntime>,
        ui: &Rc<RefCell<UiState>>,
        win: &AppWindow,
        raw: &str,
    ) {
        let mode = ui.borrow().mode.clone();
        let query_gen = rt.engine.next_generation();
        ui.borrow_mut().current_gen = query_gen;
        let (routed_mode, effective_q) = rt.engine.route_query(raw, &mode);
        let is_empty_query = effective_q.trim().is_empty();
        let (results, favorite_count, suggestion_count) = rt
            .engine
            .query_with_meta(raw, mode.clone(), query_gen, crate::core::now_epoch_secs())
            .unwrap_or_default();
        let resp = QueryResponse {
            generation: query_gen,
            mode: routed_mode.clone(),
            routed_query: (routed_mode != mode).then_some(effective_q),
            is_empty_query,
            favorite_count,
            suggestion_count,
            results,
        };
        apply_query_response(rt, ui, &win.as_weak(), resp);
    }

    fn assert_fixed_size(win: &AppWindow, host: &WindowHost, stage: &str) {
        assert_eq!(
            win.get_window_width(),
            920.0,
            "window_width drifted at {stage}"
        );
        assert_eq!(
            win.get_window_height(),
            580.0,
            "window_height drifted at {stage}"
        );
        assert_eq!(
            host.launcher_size(),
            (920, 580),
            "host launcher_size drifted at {stage}"
        );
    }

    #[test]
    #[ignore]
    fn render_visual_verification_snapshots() {
        let out_dir = std::env::var_os("WINCAST_SNAPSHOT_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("wincast_visual_snapshots"));
        std::fs::create_dir_all(&out_dir).expect("create snapshot dir");

        let temp_base = std::env::temp_dir().join(format!("wincast_vis_ws_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_base);
        std::fs::create_dir_all(&temp_base).unwrap();

        // Index the repository itself (src + root Cargo.toml/DESIGN.md) for clean, PII-free previews.
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let sw = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock_ms = Rc::new(Cell::new(0u64));
        slint::platform::set_platform(Box::new(SnapshotPlatform {
            window: sw.clone(),
            clock_ms: clock_ms.clone(),
        }))
        .expect("set software platform");

        let storage = Storage::open_in_memory().unwrap();
        let now = crate::core::now_epoch_secs();
        let _ = storage.upsert_currency_rate("USD", 1.0, now);
        let _ = storage.upsert_currency_rate("EUR", 0.92, now);
        let _ = storage.upsert_currency_rate("GBP", 0.79, now);
        let _ = storage.upsert_currency_rate("JPY", 150.2, now);
        let _ = storage.upsert_currency_rate("VND", 25_410.0, now);
        let _ = storage.upsert_clipboard_text_at("cargo build --release", now - 3600);
        let _ = storage.upsert_clipboard_text_at("https://github.com/braces157/wincast", now - 900);
        let _ = storage.upsert_clipboard_text_at(
            "Meeting moved to 3pm — ready to review Wincast v2.",
            now - 300,
        );
        let _ = storage.upsert_clipboard_text_at("#60CDFF", now - 60);
        let _ = storage.upsert_hotkey(&crate::core::types::HotkeyBinding {
            id: "100".into(),
            target_type: "command".into(),
            target_id: "mode:clipboard".into(),
            modifiers: 0x4001,
            vk: 0x56,
            display: "Alt+V".into(),
        });
        let _ = storage.upsert_hotkey(&crate::core::types::HotkeyBinding {
            id: "101".into(),
            target_type: "window".into(),
            target_id: "wm:left_half".into(),
            modifiers: 0x4003,
            vk: 0x25,
            display: "Ctrl+Alt+Left".into(),
        });

        let mut settings = AppSettings {
            favorites: vec!["mode:files".into(), "mode:clipboard".into()],
            disabled_providers: vec!["windows_open".into()],
            ..AppSettings::default()
        };
        settings.aliases.insert("mode:files".into(), "f".into());
        settings.aliases.insert("mode:ai_chat".into(), "ai".into());

        let file_index = Arc::new(FileIndexManager::start_for_roots(
            temp_base.join("idx.bin"),
            vec![repo_root.join("src"), repo_root.join("ui")],
        ));
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            let (hits, _) = file_index.search("app.slint", 5, || false);
            if !hits.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }

        let storage = Arc::new(Mutex::new(storage));
        let apps = Arc::new(AppsProvider::new());
        let open_windows = Arc::new(OpenWindowsProvider::new());
        let ai_config = Arc::new(RwLock::new(ai_config_from_settings(&settings)));
        let providers: Vec<Arc<dyn Provider>> = vec![
            Arc::new(CalculatorProvider::new(Arc::clone(&storage))),
            Arc::new(UtilitiesProvider::new()),
            apps.clone(),
            open_windows.clone(),
            Arc::new(WindowCommandsProvider::new()),
            Arc::new(QuicklinksSnippetsProvider::new(Arc::clone(&storage))),
            Arc::new(ClipboardProvider::new(Arc::clone(&storage))),
            Arc::new(FilesSearchProvider::new(Arc::clone(&file_index))),
            Arc::new(SystemCommandsProvider::new(None, None)),
            Arc::new(ScriptCommandsProvider::new(Vec::new())),
            Arc::new(AiChatProvider::new_shared(Arc::clone(&ai_config))),
        ];
        let engine = Arc::new(SearchEngine::new(providers, Arc::clone(&storage)));
        let host = Arc::new(WindowHost::new(0));
        host.set_launcher_size(920, 580);

        let clip_tx = spawn_clipboard_persist_worker(Arc::clone(&storage), temp_base.clone());
        let rt = Arc::new(SharedRuntime {
            storage,
            settings: RwLock::new(settings.clone()),
            engine,
            host,
            icons: Arc::new(IconLoader::start(temp_base.join("icons"))),
            apps,
            open_windows,
            file_index,
            ext_host: Arc::new(ExtensionHost::default()),
            ai_config,
            ai_stream: Mutex::new(None),
            ai_stream_gen: AtomicU64::new(0),
            clip_tx,
            msg_loop: Mutex::new(None),
            worker: Mutex::new(None),
        });
        let ui = Rc::new(RefCell::new(UiState::new()));
        let app = AppWindow::new().expect("create AppWindow");
        sw.set_size(PhysicalSize::new(1840, 1160));
        sw.dispatch_event(SlintWindowEvent::ScaleFactorChanged { scale_factor: 2.0 });

        apply_settings_to_runtime(&rt, &app, &settings, true);
        app.set_settings_state(build_ui_settings_state(&rt, ""));
        app.set_is_open(true);
        app.show().expect("show software window");

        const DARK_BG: [u8; 3] = [0x14, 0x1A, 0x2E];
        const LIGHT_BG: [u8; 3] = [0xDF, 0xE6, 0xF3];

        // Pre-warm shell icons for indexed source files.
        for path in [
            repo_root.join("src\\main.rs"),
            repo_root.join("ui\\app.slint"),
        ] {
            let (tx, rx) = std::sync::mpsc::channel();
            rt.icons.request(
                path.to_string_lossy().to_string(),
                Box::new(move |_| {
                    let _ = tx.send(());
                }),
            );
            let _ = rx.recv_timeout(Duration::from_millis(400));
        }

        // 1. Hero Root Search (Dark): Favorites Dock + Category Tiles + Live Inspector
        app.set_query(SharedString::new());
        run_sync_query(&rt, &ui, &app, "");
        assert_fixed_size(&app, &rt.host, "root_search_dark");
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("root-search-dark.png"),
            DARK_BG,
        );

        // 2. Math & Currency (Dark): Calculator card + Big Metric Hero + Multi-FX breakdown
        app.set_query(SharedString::from("100 usd to vnd"));
        run_sync_query(&rt, &ui, &app, "100 usd to vnd");
        assert_fixed_size(&app, &rt.host, "math_currency_dark");
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("math-currency-dark.png"),
            DARK_BG,
        );

        // 3. Clipboard History (Dark): Filter pills + Live Color Swatch Hero (#60CDFF)
        ui.borrow_mut().mode = ViewMode::Clipboard;
        app.set_query(SharedString::new());
        run_sync_query(&rt, &ui, &app, "");
        assert_fixed_size(&app, &rt.host, "clipboard_dark");
        render_shot(&sw, &clock_ms, &out_dir.join("clipboard-dark.png"), DARK_BG);

        // 4. Full-Canvas AI Answer (Dark) with structured monospace PowerShell code blocks
        ui.borrow_mut().mode = ViewMode::AiChat;
        app.set_mode_label(SharedString::from("AI Chat"));
        app.set_breadcrumb_text(SharedString::new());
        app.set_query(SharedString::from("What is using port 3000 on Windows?"));
        app.set_ai_panel_active(true);
        app.set_ai_prompt(SharedString::from("What is using port 3000 on Windows?"));
        app.set_ai_model_badge(SharedString::from("ollama · llama3.2"));
        app.set_ai_streaming(false);
        crate::ui_bridge::set_ai_response_with_blocks(
            &app,
            "Run this in PowerShell to inspect the process owning port 3000:\n\n```powershell\nGet-NetTCPConnection -LocalPort 3000 |\n  Select-Object OwningProcess, State |\n  ForEach-Object { Get-Process -Id $_.OwningProcess }\n```\n\nTo free the port immediately, stop it by PID:\n\n```powershell\nStop-Process -Id <PID> -Force\n```",
        );
        render_shot(&sw, &clock_ms, &out_dir.join("ai-panel-dark.png"), DARK_BG);
        app.set_ai_panel_active(false);

        // 5. Search Files (Dark): Colored mode scope chip, filter chip, split list + code preview
        ui.borrow_mut().mode = ViewMode::Files;
        app.set_query(SharedString::from("app.slint"));
        run_sync_query(&rt, &ui, &app, "app.slint");
        assert_fixed_size(&app, &rt.host, "search_files_dark");
        assert!(app.get_is_split_mode());
        assert!(app.get_show_preview());
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("search-files-dark.png"),
            DARK_BG,
        );

        // 6. Action Panel (Dark): Selected target header + accent row + tactile keycaps
        app.set_action_panel_open(true);
        filter_actions(&ui, &app, "");
        assert_fixed_size(&app, &rt.host, "action_panel_dark");
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("action-panel-dark.png"),
            DARK_BG,
        );
        app.set_action_panel_open(false);

        // 7. Settings Appearance (Dark): Visual Mica/Acrylic/Solid cards + 6 Accent Swatches
        open_settings_view(&rt, &app);
        app.set_settings_tab(1);
        assert_fixed_size(&app, &rt.host, "settings_appearance_dark");
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("settings-appearance-dark.png"),
            DARK_BG,
        );

        // 8. Light Mode: Settings Appearance + Hero Root Search
        {
            let mut s = rt.settings.write().unwrap_or_else(|e| e.into_inner());
            s.theme_mode = ThemeMode::Light;
        }
        app.set_dark_mode(false);
        let mut st = build_ui_settings_state(&rt, "");
        st.theme_mode = 2;
        app.set_settings_state(st);
        app.set_settings_tab(1);
        assert_fixed_size(&app, &rt.host, "settings_appearance_light");
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("settings-appearance-light.png"),
            LIGHT_BG,
        );

        close_settings_view(&rt, &app);
        ui.borrow_mut().mode = ViewMode::Root;
        app.set_query(SharedString::new());
        run_sync_query(&rt, &ui, &app, "");
        assert_fixed_size(&app, &rt.host, "root_search_light");
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("root-search-light.png"),
            LIGHT_BG,
        );

        // 9. Exact 175% Windows DPI (168 DPI = 1.75x) with 256x256 smooth curved native app icon
        {
            let mut s = rt.settings.write().unwrap_or_else(|e| e.into_inner());
            s.theme_mode = ThemeMode::Dark;
        }
        app.set_dark_mode(true);
        sw.dispatch_event(SlintWindowEvent::ScaleFactorChanged { scale_factor: 1.75 });
        sw.set_size(PhysicalSize::new(1610, 1015));
        ui.borrow_mut().mode = ViewMode::Root;
        app.set_query(SharedString::new());
        run_sync_query(&rt, &ui, &app, "");

        let app_icon_256 = synthetic_curved_app_icon_256();
        let row_px = crate::app_state::physical_icon_px(28.0, 1.75);
        let hero_px = crate::app_state::physical_icon_px(48.0, 1.75);
        assert_eq!((row_px, hero_px), (49, 84));
        let model = app.get_results();
        if let Some(mut first) = model.row_data(0) {
            first.title = SharedString::from("Antigravity");
            first.badge = SharedString::from("Application");
            first.icon = crate::app_state::rgba_to_image_sized(&app_icon_256, row_px);
            first.has_icon = true;
            model.set_row_data(0, first);
        }
        app.set_preview_eyebrow(SharedString::from("Application"));
        app.set_preview_title(SharedString::from("Antigravity"));
        app.set_preview_subtitle(SharedString::from("Windows Application"));
        app.set_preview_icon(crate::app_state::rgba_to_image_sized(
            &app_icon_256,
            hero_px,
        ));
        app.set_preview_has_icon(true);
        app.set_show_preview(true);
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("root-search-dark-dpi175.png"),
            DARK_BG,
        );

        // 10. Simple Mode (Dark @ 2x DPI): Collapsed floating bar, expanded single-column list, and Settings card
        sw.dispatch_event(SlintWindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
        {
            let mut s = rt.settings.write().unwrap_or_else(|e| e.into_inner());
            s.simple_mode = true;
        }
        let simple_settings = rt
            .settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        ui.borrow_mut().mode = ViewMode::Root;
        app.set_mode_label(SharedString::new());
        app.set_query(SharedString::new());
        apply_settings_to_runtime(&rt, &app, &simple_settings, true);
        run_sync_query(&rt, &ui, &app, "");
        assert_eq!(rt.host.launcher_geometry(), (720, 56, 580));
        assert_eq!(
            (app.get_window_width(), app.get_window_height()),
            (720.0, 56.0)
        );
        sw.set_size(PhysicalSize::new(1440, 112));
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("simple-mode-collapsed-dark.png"),
            DARK_BG,
        );

        app.set_query(SharedString::from("app"));
        handle_query_changed(&rt, &ui, &app, "app".into());
        run_sync_query(&rt, &ui, &app, "app");
        assert_eq!(rt.host.launcher_geometry(), (720, 480, 580));
        assert_eq!(
            (app.get_window_width(), app.get_window_height()),
            (720.0, 480.0)
        );
        assert!(!app.get_show_preview());
        sw.set_size(PhysicalSize::new(1440, 960));
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("simple-mode-expanded-dark.png"),
            DARK_BG,
        );

        open_settings_view(&rt, &app);
        app.set_settings_tab(1);
        assert_eq!(rt.host.launcher_geometry(), (920, 580, 580));
        assert_eq!(
            (app.get_window_width(), app.get_window_height()),
            (920.0, 580.0)
        );
        sw.set_size(PhysicalSize::new(1840, 1160));
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join("simple-mode-settings-dark.png"),
            DARK_BG,
        );

        close_settings_view(&rt, &app);
        assert_eq!(rt.host.launcher_geometry(), (720, 480, 580));

        rt.file_index.shutdown();
        let _ = std::fs::remove_dir_all(&temp_base);
    }

    fn synthetic_curved_app_icon_256() -> crate::platform::icons::RgbaIcon {
        let size = 256usize;
        let mut rgba = vec![0u8; size * size * 4];
        let half = 112.0f32;
        let radius = 44.0f32;
        for y in 0..size {
            for x in 0..size {
                let px = x as f32 - 127.5;
                let py = y as f32 - 127.5;
                let qx = px.abs() - (half - radius);
                let qy = py.abs() - (half - radius);
                let sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
                let alpha = (0.5 - sdf).clamp(0.0, 1.0);
                if alpha <= 0.0 {
                    continue;
                }
                // Rainbow arch curve inside white rounded-square tile
                let arch_y = -62.0 + 0.022 * px * px;
                let dist_arch = (py - arch_y).abs();
                let in_arch = px.abs() < 68.0 && py < 66.0;
                let stroke_cov = if in_arch {
                    (16.0 - dist_arch).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let t = ((px + 68.0) / 136.0).clamp(0.0, 1.0);
                let ar = if t < 0.35 {
                    66.0 + t * 500.0
                } else {
                    234.0 - (t - 0.35) * 260.0
                };
                let ag = if t < 0.5 {
                    133.0 + t * 180.0
                } else {
                    220.0 - (t - 0.5) * 140.0
                };
                let ab = if t < 0.5 {
                    244.0 - t * 300.0
                } else {
                    94.0 + (t - 0.5) * 290.0
                };
                let r = 252.0 * (1.0 - stroke_cov) + ar.clamp(0.0, 255.0) * stroke_cov;
                let g = 253.0 * (1.0 - stroke_cov) + ag.clamp(0.0, 255.0) * stroke_cov;
                let b = 255.0 * (1.0 - stroke_cov) + ab.clamp(0.0, 255.0) * stroke_cov;
                let i = (y * size + x) * 4;
                rgba[i] = r.round() as u8;
                rgba[i + 1] = g.round() as u8;
                rgba[i + 2] = b.round() as u8;
                rgba[i + 3] = (alpha * 255.0).round() as u8;
            }
        }
        crate::platform::icons::RgbaIcon {
            width: size as u32,
            height: size as u32,
            rgba,
        }
    }
}
