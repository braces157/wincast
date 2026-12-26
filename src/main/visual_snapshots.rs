use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter, WindowEvent as SlintWindowEvent};
use slint::{ComponentHandle, Model, PhysicalSize, SharedString};

use crate::AppWindow;
use crate::app_state::{
    SharedRuntime, UiState, apply_query_response, filter_actions, handle_query_changed,
    spawn_clipboard_persist_worker,
};
use crate::core::engine::{QueryResponse, SearchEngine};
use crate::core::settings::{AppSettings, ThemeMode};
use crate::core::storage::Storage;
use crate::core::types::ViewMode;
use crate::extensions::ai_chat::AiChatProvider;
use crate::extensions::host::ExtensionHost;
use crate::extensions::script_commands::ScriptCommandsProvider;
use crate::indexer::FileIndexManager;
use crate::platform::icons::IconLoader;
use crate::platform::window_host::WindowHost;
use crate::providers::Provider;
use crate::providers::apps::AppsProvider;
use crate::providers::calculator::CalculatorProvider;
use crate::providers::clipboard::ClipboardProvider;
use crate::providers::files_search::FilesSearchProvider;
use crate::providers::quicklinks::QuicklinksSnippetsProvider;
use crate::providers::system_commands::SystemCommandsProvider;
use crate::providers::utilities::UtilitiesProvider;
use crate::providers::window_commands::WindowCommandsProvider;
use crate::providers::windows_open::OpenWindowsProvider;
use crate::settings_ui::{
    ai_config_from_settings, apply_settings_to_runtime, build_ui_settings_state,
    close_settings_view, open_settings_view,
};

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

fn run_sync_query(rt: &Arc<SharedRuntime>, ui: &Rc<RefCell<UiState>>, win: &AppWindow, raw: &str) {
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

const SETTINGS_TABS: [(i32, &str); 8] = [
    (0, "general"),
    (2, "hotkeys"),
    (3, "shortcuts"),
    (4, "library"),
    (5, "search"),
    (6, "ai"),
    (7, "about"),
    (8, "plugins"),
];

/// Main-search queries that show plugin rows, details and pictures. None of them reads
/// personal data from this PC.
const PLUGIN_SCENES: [(&str, &str); 9] = [
    ("browse", ""),
    ("emoji", "emoji heart"),
    ("time", "time 5pm london in tokyo"),
    ("qr", "qr https://github.com/braces157/wincast"),
    ("color", "color tomato"),
    ("calendar", "cal february 2027"),
    ("cron", "cron 0 9 * * 1-5"),
    ("case", "case hello big world"),
    ("windows-settings", "bluetooth"),
];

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

    // Use repository fixtures so screenshots never expose personal files.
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
        Arc::new(crate::plugins::PluginsProvider::new(Arc::clone(&storage))),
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
    let app = crate::ui_bridge::create_window().expect("create AppWindow");
    sw.set_size(PhysicalSize::new(1840, 1160));
    sw.dispatch_event(SlintWindowEvent::ScaleFactorChanged { scale_factor: 2.0 });

    apply_settings_to_runtime(&rt, &app, &settings, true);
    app.set_settings_state(build_ui_settings_state(&rt, ""));
    app.set_is_open(true);
    app.show().expect("show software window");

    const DARK_BG: [u8; 3] = [0x14, 0x1A, 0x2E];
    const LIGHT_BG: [u8; 3] = [0xDF, 0xE6, 0xF3];

    for path in [
        repo_root.join("src\\main.rs"),
        repo_root.join("ui\\app.slint"),
    ] {
        let (tx, rx) = std::sync::mpsc::channel();
        rt.icons.request(
            path.to_string_lossy().into_owned(),
            Box::new(move |_| {
                let _ = tx.send(());
            }),
        );
        let _ = rx.recv_timeout(Duration::from_millis(400));
    }

    app.set_query(SharedString::new());
    run_sync_query(&rt, &ui, &app, "");
    assert_fixed_size(&app, &rt.host, "root_search_dark");
    render_shot(
        &sw,
        &clock_ms,
        &out_dir.join("root-search-dark.png"),
        DARK_BG,
    );

    app.set_query(SharedString::from("100 usd to vnd"));
    run_sync_query(&rt, &ui, &app, "100 usd to vnd");
    assert_fixed_size(&app, &rt.host, "math_currency_dark");
    render_shot(
        &sw,
        &clock_ms,
        &out_dir.join("math-currency-dark.png"),
        DARK_BG,
    );

    ui.borrow_mut().mode = ViewMode::Clipboard;
    app.set_query(SharedString::new());
    run_sync_query(&rt, &ui, &app, "");
    assert_fixed_size(&app, &rt.host, "clipboard_dark");
    render_shot(&sw, &clock_ms, &out_dir.join("clipboard-dark.png"), DARK_BG);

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

    for dark in [true, false] {
        app.set_dark_mode(dark);
        let (theme, backdrop) = if dark {
            ("dark", DARK_BG)
        } else {
            ("light", LIGHT_BG)
        };
        for (name, query) in PLUGIN_SCENES {
            let browse = name == "browse";
            let mode = if browse {
                crate::plugins::browse_mode()
            } else {
                ViewMode::Root
            };
            app.set_mode_label(mode.label().into());
            ui.borrow_mut().mode = mode;
            app.set_query(SharedString::from(query));
            run_sync_query(&rt, &ui, &app, query);
            assert_fixed_size(&app, &rt.host, name);
            let path = out_dir.join(format!("plugin-{name}-{theme}.png"));
            render_shot(&sw, &clock_ms, &path, backdrop);
        }
    }
    app.set_dark_mode(true);
    app.set_mode_label(SharedString::new());

    open_settings_view(&rt, &app);
    app.set_settings_tab(1);
    assert_fixed_size(&app, &rt.host, "settings_appearance_dark");
    render_shot(
        &sw,
        &clock_ms,
        &out_dir.join("settings-appearance-dark.png"),
        DARK_BG,
    );
    for (tab, name) in SETTINGS_TABS {
        app.set_settings_tab(tab);
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join(format!("settings-{name}-dark.png")),
            DARK_BG,
        );
    }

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
    for (tab, name) in SETTINGS_TABS {
        app.set_settings_tab(tab);
        render_shot(
            &sw,
            &clock_ms,
            &out_dir.join(format!("settings-{name}-light.png")),
            LIGHT_BG,
        );
    }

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

    let app_icon_256 = Arc::new(synthetic_curved_app_icon_256());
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

    sw.dispatch_event(SlintWindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    {
        let mut s = rt.settings.write().unwrap_or_else(|e| e.into_inner());
        s.simple_mode = true;
    }
    let simple_settings = rt.settings_snapshot();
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
