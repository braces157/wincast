//! Prints how long one keystroke and one frame take on this PC.
//!
//! `cargo test --release timing_report -- --ignored --nocapture`
//! Uses the real file index roots unless `WINCAST_TIMING_ROOT` names one folder. Reads only.

use std::cell::Cell;
use std::hint::black_box;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, ModelRc, PhysicalSize, VecModel};

use crate::UiResultItem;
use crate::core::engine::SearchEngine;
use crate::core::settings::AppSettings;
use crate::core::storage::Storage;
use crate::core::types::{QueryContext, SearchPrefs, ViewMode};
use crate::indexer::FileIndexManager;
use crate::plugins::PluginsProvider;
use crate::providers::Provider;
use crate::providers::apps::AppsProvider;
use crate::providers::calculator::CalculatorProvider;
use crate::providers::files_search::FilesSearchProvider;
use crate::providers::quicklinks::QuicklinksSnippetsProvider;
use crate::providers::system_commands::SystemCommandsProvider;
use crate::providers::utilities::UtilitiesProvider;
use crate::providers::window_commands::WindowCommandsProvider;

const QUERIES: [&str; 8] = [
    "c",
    "ch",
    "chrome",
    "visual studio",
    "report",
    "2+2",
    "10 km in miles",
    "zzzqqq",
];

/// Median of `rounds` runs, in microseconds.
fn median_us(rounds: usize, mut run: impl FnMut()) -> f64 {
    let mut times: Vec<Duration> = (0..rounds)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed()
        })
        .collect();
    times.sort_unstable();
    times[rounds / 2].as_secs_f64() * 1e6
}

#[test]
#[ignore = "timing report"]
fn keystroke() {
    let work = std::env::temp_dir().join(format!("wincast-timing-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let snapshot = work.join("index.bin");
    let start = Instant::now();
    let index = Arc::new(match std::env::var_os("WINCAST_TIMING_ROOT") {
        Some(root) => FileIndexManager::start_for_roots(snapshot, vec![PathBuf::from(root)]),
        None => FileIndexManager::start(snapshot),
    });
    let limit = Instant::now() + Duration::from_secs(90);
    std::thread::sleep(Duration::from_millis(300));
    while index.status_summary().is_indexing && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(50));
    }
    let files = index.status_summary().file_count;
    println!("index: {files} files after {:.1?}", start.elapsed());

    let storage = Arc::new(Mutex::new(Storage::open_in_memory().unwrap()));
    let providers: Vec<Arc<dyn Provider>> = vec![
        Arc::new(CalculatorProvider::new(Arc::clone(&storage))),
        Arc::new(UtilitiesProvider::new()),
        Arc::new(PluginsProvider::new(Arc::clone(&storage))),
        Arc::new(AppsProvider::new()),
        Arc::new(WindowCommandsProvider::new()),
        Arc::new(QuicklinksSnippetsProvider::new(Arc::clone(&storage))),
        Arc::new(FilesSearchProvider::new(Arc::clone(&index))),
        Arc::new(SystemCommandsProvider::new(None, None)),
    ];
    std::thread::sleep(Duration::from_secs(2));
    let plugins = crate::plugins::enabled_set(&AppSettings::default());
    let engine = SearchEngine::new(providers.clone(), storage);
    engine.update_prefs(|prefs| prefs.plugins = plugins);

    print!("{:<16}{:>9}", "microseconds", "total");
    providers
        .iter()
        .for_each(|p| print!("{:>9}", p.id().get(..8).unwrap_or(p.id())));
    println!();
    for query in QUERIES {
        let total = median_us(15, || {
            black_box(engine.query(query, ViewMode::Root));
        });
        print!("{query:<16}{total:>9.0}");
        let ctx = QueryContext {
            raw_query: query.into(),
            query: query.into(),
            mode: ViewMode::Root,
            generation: 1,
            cancel_gen: Arc::new(AtomicU64::new(1)),
            prefs: SearchPrefs {
                plugins,
                ..SearchPrefs::default()
            },
        };
        for provider in &providers {
            let each = median_us(15, || {
                black_box(provider.query(&ctx));
            });
            print!("{each:>9.0}");
        }
        println!();
    }
    index.shutdown();
    std::fs::remove_dir_all(&work).unwrap();
}

struct TimingPlatform {
    window: Rc<MinimalSoftwareWindow>,
    clock_ms: Rc<Cell<u64>>,
}

impl Platform for TimingPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.clock_ms.get())
    }
}

#[test]
#[ignore = "timing report"]
fn frame() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clock_ms = Rc::new(Cell::new(0));
    slint::platform::set_platform(Box::new(TimingPlatform {
        window: window.clone(),
        clock_ms: clock_ms.clone(),
    }))
    .unwrap();
    let start = Instant::now();
    let app = crate::ui_bridge::create_window().unwrap();
    println!(
        "create window   {:>9.0} us",
        start.elapsed().as_secs_f64() * 1e6
    );
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    window.set_size(PhysicalSize::new(1840, 1160));
    let rows: Vec<UiResultItem> = (0..30)
        .map(|index| UiResultItem {
            id: format!("row{index}").into(),
            title: format!("Result number {index}").into(),
            subtitle: "A subtitle with a few more words in it".into(),
            badge: "Application".into(),
            ..Default::default()
        })
        .collect();
    let model = Rc::new(VecModel::from(rows));
    app.set_results(ModelRc::from(model));
    app.set_is_open(true);
    app.show().unwrap();

    let size = window.size();
    let (width, height) = (size.width as usize, size.height as usize);
    let mut buffer = vec![PremultipliedRgbaColor::default(); width * height];
    let mut draw = |label: &str, rounds: usize, change: &mut dyn FnMut(usize)| {
        let mut round = 0;
        let each = median_us(rounds, || {
            change(round);
            round += 1;
            clock_ms.set(clock_ms.get() + 200);
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| {
                black_box(renderer.render(&mut buffer, width));
            });
        });
        println!("{label:<16}{each:>9.0} us");
    };
    draw("first frame", 1, &mut |_| {});
    draw("whole window", 15, &mut |_| {
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
        app.set_dark_mode(!app.get_dark_mode());
    });
    draw("move selection", 15, &mut |round| {
        app.set_selected_index(round as i32 % 8)
    });
    draw("type a letter", 15, &mut |round| {
        app.set_query("abcdefghijklmno"[..round + 1].into())
    });
}
