use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use crate::app_state::{SharedRuntime, spawn_clipboard_persist_worker};
use crate::core::engine::SearchEngine;
use crate::core::settings::AppSettings;
use crate::core::storage::Storage;
use crate::extensions::ai_chat::AiChatProvider;
use crate::extensions::host::ExtensionHost;
use crate::extensions::script_commands::ScriptCommandsProvider;
use crate::indexer::FileIndexManager;
use crate::platform::icons::IconLoader;
use crate::platform::startup::is_launch_at_startup_enabled;
use crate::platform::window_host::WindowHost;
use crate::plugins::PluginsProvider;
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
use crate::settings_ui::ai_config_from_settings;

pub(super) fn build_runtime(storage: Storage) -> Arc<SharedRuntime> {
    let data_dir = Storage::data_dir();
    let mut settings = AppSettings::load(&storage);
    settings.launch_at_startup = is_launch_at_startup_enabled();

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
        Arc::new(PluginsProvider::new(Arc::clone(&storage))),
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
        // The folder that "Open Scripts Folder" opens.
        Arc::new(ScriptCommandsProvider::new(vec![data_dir.join("scripts")])),
        Arc::new(SmartPasteProvider::new(Arc::clone(&ai_config))),
        Arc::new(AiChatProvider::new_shared(Arc::clone(&ai_config))),
    ];

    let engine = Arc::new(SearchEngine::new(providers, Arc::clone(&storage)));
    let host = Arc::new(WindowHost::new(0));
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

pub(super) fn spawn_clipboard_cleanup(rt: &SharedRuntime, settings: &AppSettings) {
    let storage_cleanup = Arc::clone(&rt.storage);
    let clip_dir = Storage::data_dir().join("clipboard");
    let retention_days = settings.clipboard_retention_days;
    let max_image_mb = settings.clipboard_max_image_mb;
    let _ = std::thread::Builder::new()
        .name("wincast-clip-cleanup".to_string())
        .spawn(move || {
            let mut to_delete = Vec::new();
            if let Ok(storage) = storage_cleanup.lock() {
                if let Ok(pruned) = storage.prune_expired_clipboard(retention_days) {
                    to_delete.extend(pruned);
                }
                let max_bytes = u64::from(max_image_mb) * 1024 * 1024;
                if let Ok(pruned) = storage.prune_clipboard_images_to_budget(max_bytes) {
                    to_delete.extend(pruned);
                }
            }
            let mut pruned_any = !to_delete.is_empty();
            if pruned_any {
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
