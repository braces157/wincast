use super::actions::PasteTarget;
use super::clipboard_persist::{ClipboardCapture, persist_job, set_clipboard_pause};
use super::icons::show_late_icon;
use super::{
    ClipboardPersistJob, ClipboardRuntime, SharedRuntime, UiState, apply_query_response,
    effective_scale_factor, execute_selected_action, handle_back, handle_dispatch_key_chord,
    handle_escape, hide_and_release_ui, hide_immediately, is_simple_collapsed, physical_icon_px,
    quicklink_hotkey_id, spawn_clipboard_persist_worker, sync_selection_ui, wake_launcher,
};
use crate::AppWindow;
use crate::core::engine::{QueryResponse, SearchEngine};
use crate::core::settings::AppSettings;
use crate::core::storage::Storage;
use crate::core::types::{ActionItem, IconSource, PreviewContent, ResultItem, ViewMode};
use crate::extensions::host::ExtensionHost;
use crate::indexer::FileIndexManager;
use crate::platform::icons::{IconLoader, RgbaIcon};
use crate::platform::window_host::WindowHost;
use crate::providers::apps::AppsProvider;
use crate::providers::quicklinks::encode_quicklink_item_id;
use crate::providers::windows_open::OpenWindowsProvider;
use crate::settings_ui::close_settings_view;
use slint::{ComponentHandle, Model};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter, WindowEvent};

thread_local! {
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct TestPlatform;
impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        WINDOW.set(Some(window.clone()));
        Ok(window)
    }
}

/// Paints the window and tells how much of it that touched, in percent.
fn paint() -> f32 {
    let window = WINDOW.with_borrow(|window| window.clone().unwrap());
    let size = window.size();
    let mut buffer = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
    let mut painted = 0;
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        let region = renderer.render(&mut buffer, size.width as usize);
        painted = region
            .iter()
            .map(|(_, part)| part.width * part.height)
            .sum();
    });
    painted as f32 * 100.0 / (size.width * size.height) as f32
}

/// Also when a test fails: joining the workers while the thread ends would hang the whole run.
struct ClearContext;
impl Drop for ClearContext {
    fn drop(&mut self) {
        crate::UI_CTX.with(|ctx| ctx.take());
    }
}

fn with_window(run: impl FnOnce(&Arc<SharedRuntime>, &Rc<RefCell<UiState>>, &AppWindow)) {
    thread_local! {
        static PLATFORM: () = slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    }
    PLATFORM.with(|_| ());
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "wincast-ui-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).unwrap();
    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let settings = AppSettings {
        simple_mode: false,
        ..Default::default()
    };
    let rt = Arc::new(SharedRuntime {
        engine: Arc::new(SearchEngine::new(vec![], storage.clone())),
        host: Arc::new(WindowHost::new(0)),
        icons: Arc::new(IconLoader::start(dir.join("icons"))),
        apps: Arc::new(AppsProvider::new()),
        open_windows: Arc::new(OpenWindowsProvider::new()),
        file_index: Arc::new(FileIndexManager::start_for_roots(dir.join("index"), vec![])),
        ext_host: Arc::new(ExtensionHost::default()),
        ai_config: Arc::new(RwLock::new(crate::settings_ui::ai_config_from_settings(
            &settings,
        ))),
        ai_stream: Mutex::new(None),
        ai_stream_gen: AtomicU64::new(0),
        clip_tx: spawn_clipboard_persist_worker(storage.clone(), dir.clone()),
        msg_loop: Mutex::new(None),
        worker: Mutex::new(None),
        storage,
        settings: RwLock::new(settings),
    });
    let ui = Rc::new(RefCell::new(UiState::new()));
    let win = crate::ui_bridge::create_window().unwrap();
    win.set_is_open(true);
    rt.host.set_logical_open(true);
    crate::UI_CTX.with(|ctx| ctx.replace(Some((rt.clone(), ui.clone(), win.as_weak()))));
    let clear = ClearContext;
    run(&rt, &ui, &win);
    drop(clear);
    drop(win);
    drop(ui);
    assert_eq!(
        Arc::strong_count(&rt),
        1,
        "timers must not retain background workers"
    );
    drop(rt);
    let _ = std::fs::remove_dir_all(dir);
}

fn response(mode: ViewMode) -> QueryResponse {
    QueryResponse {
        generation: 1,
        mode,
        routed_query: None,
        is_empty_query: false,
        favorite_count: 1,
        suggestion_count: 1,
        results: ["apps", "apps", "apps", "apps", "files"]
            .into_iter()
            .enumerate()
            .map(|(idx, provider_id)| ResultItem {
                id: format!("row{idx}"),
                provider_id,
                title: format!("Item {idx}"),
                subtitle: String::new(),
                badge: String::new(),
                icon: IconSource::Symbol("files".into()),
                score: 0,
                preview: PreviewContent::None,
                actions: vec![ActionItem::new("open", "Open item", "Enter")],
                keywords: vec![],
            })
            .collect(),
    }
}

#[test]
fn escape_preserves_priority_and_reset_policy() {
    with_window(|rt, ui, win| {
        ui.borrow_mut().mode = ViewMode::Files;
        rt.engine
            .update_prefs(|prefs| prefs.folder_scope = Some("scope".into()));
        win.set_query("query".into());
        win.set_settings_open(true);
        win.set_action_panel_open(true);
        win.set_ai_panel_active(true);
        let escape = || handle_escape(rt, ui, win);
        escape();
        assert!(!win.get_settings_open() && win.get_action_panel_open());
        escape();
        assert!(!win.get_action_panel_open() && win.get_ai_panel_active());
        escape();
        assert!(!win.get_ai_panel_active());
        assert_eq!(win.get_query(), "query");
        escape();
        assert!(win.get_query().is_empty() && rt.engine.prefs().folder_scope.is_some());
        escape();
        assert!(rt.engine.prefs().folder_scope.is_none());
        assert_eq!(ui.borrow().mode, ViewMode::Files);
        escape();
        assert!(ui.borrow().mode.is_root() && win.get_is_open());
        rt.settings.write().unwrap().reset_on_hide = false;
        ui.borrow_mut().results = response(ViewMode::Root).results;
        escape();
        assert!(!win.get_is_open() && !ui.borrow().results.is_empty());
        rt.settings.write().unwrap().reset_on_hide = true;
        hide_and_release_ui(rt, ui, win);
        assert!(ui.borrow().results.is_empty());
        assert!(!ui.borrow().accept_responses);
    });
}

#[test]
fn query_projection_preserves_sections_selection_and_icons() {
    with_window(|rt, ui, win| {
        ui.borrow_mut().selected_index = 3;
        rt.settings.write().unwrap().favorites.push("row0".into());
        apply_query_response(rt, ui, &win.as_weak(), response(ViewMode::Root));
        let rows = win.get_results();
        assert_eq!(rows.row_count(), 5);
        let sections: Vec<_> = rows
            .iter()
            .map(|r| (r.section.to_string(), r.section_count_before))
            .collect();
        assert_eq!(
            sections,
            [
                ("Favorites".into(), 0),
                ("Suggestions".into(), 1),
                ("Results".into(), 2),
                ("".into(), 3),
                ("Files".into(), 3)
            ]
        );
        let row = rows.row_data(0).unwrap();
        assert!(row.is_favorite && !row.has_icon);
        assert_eq!(row.icon_text, "files");
        assert_eq!(win.get_selected_index(), 0);
        assert_eq!(ui.borrow().selected_index, 0);
        assert_eq!(win.get_primary_action_label(), "Open item");
    });
}

#[test]
fn only_what_changed_is_painted_again() {
    with_window(|rt, ui, win| {
        win.window().set_size(slint::PhysicalSize::new(920, 580));
        win.show().unwrap();
        let show = |changed: Option<usize>| {
            let mut resp = response(ViewMode::Root);
            if let Some(idx) = changed {
                resp.results[idx].title = "Another item".into();
            }
            apply_query_response(rt, ui, &win.as_weak(), resp);
        };
        show(None);
        assert_eq!(paint(), 100.0);
        show(None);
        assert_eq!(paint(), 0.0, "the same results");
        show(Some(3));
        let row = paint();
        assert!((0.1..10.0).contains(&row), "one other row: {row} %");

        win.set_selected_index(1);
        let step = paint();
        assert!(
            (0.1..15.0).contains(&step),
            "a step of the selection: {step} %"
        );
        ui.borrow_mut().selected_index = 1;
        sync_selection_ui(rt, ui, win);
        let details = paint();
        assert!(
            (0.1..15.0).contains(&details),
            "the details of another row: {details} %"
        );
    });
}

#[test]
fn a_late_icon_does_not_move_the_details_of_a_file() {
    with_window(|rt, ui, win| {
        let mut resp = response(ViewMode::Root);
        for item in &mut resp.results {
            item.icon = IconSource::ShellPath("missing".into());
        }
        resp.results[4].preview = PreviewContent::Rich {
            title: "notes.txt".into(),
            text: "content".into(),
            is_code: false,
            image_path: None,
            meta: vec![],
        };
        apply_query_response(rt, ui, &win.as_weak(), resp);
        let icon = Arc::new(RgbaIcon {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        });
        for (row, has_place) in [(0, true), (4, false)] {
            ui.borrow_mut().selected_index = row;
            sync_selection_ui(rt, ui, win);
            assert!(!win.get_preview_has_icon());
            show_late_icon(rt, ui, win, row, &format!("row{row}"), true, &icon);
            assert!(win.get_results().row_data(row).unwrap().has_icon);
            assert_eq!(win.get_preview_has_icon(), has_place);
        }
    });
}

#[test]
fn the_action_panel_takes_the_keyboard_and_gives_it_back() {
    with_window(|rt, ui, win| {
        crate::callbacks::wire_callbacks(win, rt, ui);
        win.window().set_size(slint::PhysicalSize::new(920, 580));
        win.show().unwrap();
        win.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        win.invoke_focus_input();
        apply_query_response(rt, ui, &win.as_weak(), response(ViewMode::Root));
        paint();
        // As quick as a macro key: released before any time passes, when a panel that fades in
        // is still transparent. Slint takes the keyboard away from anything invisible.
        let press = |keys: &[&str]| {
            let texts = keys.iter().map(|key| slint::SharedString::from(*key));
            for text in texts.clone() {
                win.window()
                    .dispatch_event(WindowEvent::KeyPressed { text });
            }
            for text in texts.rev() {
                win.window()
                    .dispatch_event(WindowEvent::KeyReleased { text });
            }
            paint();
        };
        let control = slint::SharedString::from(slint::platform::Key::Control);
        press(&["a"]);
        assert_eq!(win.get_query(), "a");
        press(&[&control, "k"]);
        assert!(win.get_action_panel_open());
        press(&["b"]);
        assert_eq!(
            (win.get_action_filter(), win.get_query()),
            ("b".into(), "a".into())
        );
        press(&[&control, "k"]);
        assert!(!win.get_action_panel_open());
        press(&["c"]);
        assert_eq!(
            (win.get_action_filter(), win.get_query()),
            ("b".into(), "ac".into())
        );
        win.hide().unwrap();
    });
}

#[test]
fn slow_paste_completion_cannot_target_reopened_launcher_session() {
    with_window(|rt, ui, win| {
        let target = PasteTarget::new(ui, 41);
        let session = ui.borrow().launcher_session;
        assert!(target.is_current(session, true, 41));
        assert!(!target.is_current(session, false, 41));
        assert!(!target.is_current(session, true, 42));
        assert!(!PasteTarget::new(ui, 0).is_current(session, true, 0));
        hide_immediately(rt, win);
        wake_launcher(rt, ui, win);
        assert!(!target.is_current(ui.borrow().launcher_session, true, 41));
    });
}

#[test]
fn hiding_the_launcher_marks_the_slint_window_hidden() {
    // Slint keeps retrying a pending redraw at the monitor refresh rate while it believes
    // the window is on screen, so a Win32-only hide would burn CPU around the clock.
    with_window(|rt, ui, win| {
        wake_launcher(rt, ui, win);
        assert!(win.window().is_visible());
        hide_immediately(rt, win);
        assert!(!win.window().is_visible());
        wake_launcher(rt, ui, win);
        assert!(win.window().is_visible());
        hide_and_release_ui(rt, ui, win);
        assert!(!win.window().is_visible());
    });
}

#[test]
fn appearance_save_does_not_resume_timed_clipboard_pause() {
    with_window(|rt, ui, win| {
        let mut settings = rt.settings.read().unwrap().clone();
        settings.clipboard_enabled = true;
        let apply =
            |s: &AppSettings| crate::settings_ui::apply_settings_to_runtime(rt, win, s, true);
        let capture = || *rt.clip_tx.capture.lock().unwrap();
        set_clipboard_pause(rt, ui, &win.as_weak(), win, 5);
        let paused = capture();
        assert!(
            matches!(paused,ClipboardCapture::PausedUntil(deadline) if deadline > Instant::now())
        );
        settings.accent_preset = 3;
        apply(&settings);
        assert_eq!(capture(), paused);
        set_clipboard_pause(rt, ui, &win.as_weak(), win, 0);
        assert_eq!(capture(), ClipboardCapture::Capturing);
        set_clipboard_pause(rt, ui, &win.as_weak(), win, 5);
        settings.clipboard_enabled = false;
        apply(&settings);
        set_clipboard_pause(rt, ui, &win.as_weak(), win, 0);
        assert_eq!(capture(), ClipboardCapture::Disabled);
        settings.clipboard_enabled = true;
        apply(&settings);
        assert_eq!(capture(), ClipboardCapture::Capturing);
    });
}

#[test]
fn quicklink_hotkey_roundtrips_provider_item_id() {
    with_window(|rt, ui, win| {
        crate::settings_ui::wire_settings_callbacks(win, rt, ui);
        let id = "ql:docs";
        let encoded = encode_quicklink_item_id(id);
        let mut item = response(ViewMode::Root).results.remove(0);
        item.provider_id = "quicklinks";
        item.id = format!("{encoded}private query");
        ui.borrow_mut().results.push(item);
        rt.storage
            .lock()
            .unwrap()
            .upsert_hotkey(&crate::core::types::HotkeyBinding {
                id: "117".into(),
                target_type: "quicklink".into(),
                target_id: id.into(),
                modifiers: 1,
                vk: 65,
                display: "Alt+A".into(),
            })
            .unwrap();
        execute_selected_action(rt, ui, &win.as_weak(), Some("assign_hotkey".into()));
        let recording = win.get_recording_keybind();
        assert_eq!(recording.as_str(), format!("global:quicklink:{encoded}"));
        win.invoke_settings_record_keybind(recording, "Ctrl+Alt+Q".into());
        let bindings = rt.storage.lock().unwrap().list_hotkeys().unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].id, "117");
        assert_eq!(bindings[0].target_id, encoded);
        assert_eq!(quicklink_hotkey_id(id), encoded);
        assert_eq!(quicklink_hotkey_id(&bindings[0].target_id), encoded);
    });
}

#[test]
fn clear_clipboard_invalidates_pending_capture_and_preserves_pins_when_requested() {
    let storage = Mutex::new(Storage::open_in_memory().unwrap());
    let (tx, rx) = mpsc::sync_channel(1);
    let clip = ClipboardRuntime {
        tx,
        clipboard_clear_epoch: Arc::new(AtomicU64::new(0)),
        capture: Mutex::new(ClipboardCapture::Capturing),
    };
    let image = std::env::temp_dir().join(format!("wincast-clear-{}.png", std::process::id()));
    std::fs::write(&image, b"image").unwrap();
    {
        let db = storage.lock().unwrap();
        let (id, _) = db.upsert_clipboard_text("pinned").unwrap();
        db.toggle_clipboard_pin(id).unwrap();
        db.upsert_clipboard_image_with_source("image", &image.to_string_lossy(), "image", None, 10)
            .unwrap();
    }
    let enqueue = || {
        clip.enqueue(ClipboardPersistJob::Text {
            text: "queued".into(),
            source_app: None,
            limit: 10,
        })
    };
    let drain = || {
        let (epoch, job) = rx.try_recv().unwrap();
        persist_job(
            &storage,
            &std::env::temp_dir(),
            &clip.clipboard_clear_epoch,
            epoch,
            job,
            &mut 0,
        )
    };
    enqueue();
    clip.clear(&storage, true).unwrap();
    assert!(!image.exists(), "cleanup must survive a full queue");
    assert!(!drain());
    let rows = storage.lock().unwrap().list_clipboard(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].pinned);
    enqueue();
    assert!(drain());
    enqueue();
    clip.clear(&storage, false).unwrap();
    assert!(!drain());
    assert!(
        storage
            .lock()
            .unwrap()
            .list_clipboard(10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn collapsed_root_rejects_late_files_response() {
    with_window(|rt, ui, win| {
        rt.settings.write().unwrap().simple_mode = true;
        let mut late = response(ViewMode::Files);
        late.generation = rt.engine.next_generation();
        ui.borrow_mut().current_gen = late.generation;
        ui.borrow_mut().mode = ViewMode::Files;
        handle_back(rt, ui, win);
        assert!(ui.borrow().current_gen > late.generation);
        apply_query_response(rt, ui, &win.as_weak(), late);
        assert!(ui.borrow().results.is_empty());
        assert!(is_simple_collapsed(rt, win));
        assert!(!win.get_show_file_filter());
    });
}

#[test]
fn closing_settings_restores_selected_preview_after_image_completion() {
    with_window(|rt, ui, win| {
        let path = std::env::temp_dir().join(format!("wincast-preview-{}.png", std::process::id()));
        {
            let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[255, 0, 0, 255])
                .unwrap();
        }
        let mut items = response(ViewMode::Clipboard).results;
        items[1].provider_id = "clipboard";
        items[1].preview = PreviewContent::ImagePath(path.clone());
        {
            let mut st = ui.borrow_mut();
            st.mode = ViewMode::Clipboard;
            st.selected_index = 1;
            st.results = items;
        }
        win.set_settings_open(true);
        win.set_preview_loading(true);
        let (tx, rx) = mpsc::channel();
        rt.icons.request_png_preview(
            rt.icons.next_preview_gen(),
            path.clone(),
            physical_icon_px(380.0, effective_scale_factor(rt, win)),
            Box::new(move |_, bmp| tx.send(bmp.is_some()).unwrap()),
        );
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        close_settings_view(rt, win);
        assert_eq!(win.get_preview_title(), "Item 1");
        assert!(win.get_has_preview_image());
        assert!(!win.get_preview_loading());
        std::fs::remove_file(path).unwrap();
    });
}

#[test]
fn ai_canvas_rejects_hidden_action_panel_shortcut() {
    with_window(|rt, ui, win| {
        crate::callbacks::wire_callbacks(win, rt, ui);
        let toggle = || handle_dispatch_key_chord(rt, ui, &win.as_weak(), "Ctrl+K");
        win.set_ai_panel_active(true);
        assert!(toggle());
        assert!(!win.get_action_panel_open());
        win.set_ai_panel_active(false);
        assert!(toggle() && win.get_action_panel_open());
        assert!(toggle() && !win.get_action_panel_open());
    });
}

#[test]
fn failed_favorite_save_never_reports_success() {
    with_window(|rt, ui, win| {
        let path = std::env::temp_dir().join(format!("wincast-save-{}.db", std::process::id()));
        let db = Storage::open(&path).unwrap();
        db.upsert_hotkey(&crate::core::types::HotkeyBinding {
            id: "100".into(),
            target_type: "app".into(),
            target_id: "row0".into(),
            modifiers: 1,
            vk: 65,
            display: "Alt+A".into(),
        })
        .unwrap();
        rusqlite::Connection::open(&path).unwrap().execute_batch("
            CREATE TRIGGER fail_save BEFORE INSERT ON settings BEGIN SELECT RAISE(ABORT,'save failure'); END;
            CREATE TRIGGER fail_remove BEFORE DELETE ON hotkeys BEGIN SELECT RAISE(ABORT,'delete failure'); END;
        ").unwrap();
        let original = std::mem::replace(&mut *rt.storage.lock().unwrap(), db);
        ui.borrow_mut().results = response(ViewMode::Root).results;
        win.set_action_panel_open(true);
        execute_selected_action(rt, ui, &win.as_weak(), Some("toggle_favorite".into()));
        assert!(win.get_toast_is_warning());
        assert!(win.get_toast_message().starts_with("Save failed"));
        assert!(win.get_action_panel_open());
        assert!(!rt.settings.read().unwrap().is_favorite("row0"));
        assert!(rt.engine.prefs().favorites.is_empty());
        crate::settings_ui::wire_settings_callbacks(win, rt, ui);
        crate::settings_ui::refresh_settings_lists(rt, win);
        win.invoke_settings_remove_global_hotkey("100".into());
        assert!(win.get_toast_message().starts_with("Hotkey removal failed"));
        assert_eq!(win.get_settings_global_hotkeys().row_count(), 1);
        assert!(win.get_settings_status().is_empty());
        assert_eq!(rt.storage.lock().unwrap().list_hotkeys().unwrap().len(), 1);
        *rt.storage.lock().unwrap() = original;
        std::fs::remove_file(path).unwrap();
    });
}

#[test]
fn settings_lists_resolve_library_names_for_hotkeys_aliases_and_favorites() {
    with_window(|rt, _, win| {
        let id = encode_quicklink_item_id("docs");
        {
            let db = rt.storage.lock().unwrap();
            db.upsert_quicklink(&crate::core::types::Quicklink {
                id: "docs".into(),
                name: "Docs".into(),
                keyword: "d".into(),
                template: "https://example.test".into(),
            })
            .unwrap();
            db.upsert_snippet(&crate::core::types::Snippet {
                id: "sig".into(),
                name: "Signature".into(),
                keyword: "s".into(),
                body: "Thanks".into(),
            })
            .unwrap();
            db.upsert_hotkey(&crate::core::types::HotkeyBinding {
                id: "100".into(),
                target_type: "quicklink".into(),
                target_id: "docs".into(),
                modifiers: 1,
                vk: 65,
                display: "Alt+A".into(),
            })
            .unwrap();
        }
        rt.settings.write().unwrap().favorites.push(id);
        rt.settings
            .write()
            .unwrap()
            .aliases
            .insert("snippet:sig".into(), "thank".into());
        crate::settings_ui::refresh_settings_lists(rt, win);
        assert_eq!(
            win.get_settings_favorites().row_data(0).unwrap().title,
            "Docs"
        );
        assert_eq!(
            win.get_settings_aliases().row_data(0).unwrap().title,
            "Signature"
        );
        assert_eq!(
            win.get_settings_global_hotkeys().row_data(0).unwrap().title,
            "Docs"
        );
    });
}

#[test]
fn stale_capture_epoch_event_is_dropped_after_clear() {
    with_window(|rt, ui, win| {
        let before_clear_epoch = rt
            .clip_tx
            .clear_epoch()
            .load(std::sync::atomic::Ordering::Acquire);
        rt.clip_tx.clear(&rt.storage, false).unwrap();

        let weak = win.as_weak();
        super::handle_platform_event(
            rt,
            ui,
            &weak,
            crate::platform::message_loop::PlatformEvent::ClipboardText {
                hash: "late-hash".into(),
                text: "late-capture".into(),
                source_app: Some("notepad".into()),
                capture_epoch: before_clear_epoch,
            },
        );
        // Drain persist worker by performing a quick sync check via storage after sleep/barrier.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            rt.storage
                .lock()
                .unwrap()
                .list_clipboard(10)
                .unwrap()
                .is_empty()
        );
    });
}
