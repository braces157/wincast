use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use directories::BaseDirs;

use super::{CLIPBOARD_MAX_UNPINNED, Storage};
use rusqlite::{Connection, OptionalExtension, params};

const DEFAULTS_SEEDED_KEY: &str = "defaults_seeded_v1";

const SCHEMA_SQL: &str = "
PRAGMA auto_vacuum = INCREMENTAL;
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA foreign_keys=ON;
PRAGMA journal_size_limit = 8388608;
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -8192;
CREATE TABLE IF NOT EXISTS frecency (
    item_key TEXT PRIMARY KEY, launches INTEGER NOT NULL, last_used_epoch INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS clipboard_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT, hash TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
    text_content TEXT, image_path TEXT, preview_text TEXT NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, last_copied_at INTEGER NOT NULL,
    source_app TEXT
);
CREATE INDEX IF NOT EXISTS idx_clip_sort ON clipboard_history (pinned DESC, last_copied_at DESC);
CREATE TABLE IF NOT EXISTS quicklinks (
    id TEXT PRIMARY KEY, keyword TEXT NOT NULL, name TEXT NOT NULL, template TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS snippets (
    id TEXT PRIMARY KEY, keyword TEXT NOT NULL, name TEXT NOT NULL, body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS hotkeys (
    id TEXT PRIMARY KEY, target_type TEXT NOT NULL, target_id TEXT NOT NULL,
    modifiers INTEGER NOT NULL, vk INTEGER NOT NULL, display TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS currency_rates (
    code TEXT PRIMARY KEY, rate_per_usd REAL NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS plugin_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT, plugin TEXT NOT NULL, body TEXT NOT NULL,
    done INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL
);
";

impl Storage {
    pub fn data_dir() -> PathBuf {
        if let Some(custom) = std::env::var_os("WINCAST_DATA_DIR")
            && !custom.is_empty()
        {
            let dir = PathBuf::from(custom);
            let _ = std::fs::create_dir_all(&dir);
            return dir;
        }
        BaseDirs::new()
            .map(|b| b.data_local_dir().join("Wincast"))
            .unwrap_or_else(|| PathBuf::from(".wincast"))
    }

    pub fn open_default() -> Result<Self> {
        let dir = Self::data_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        Self::open(&dir.join("wincast.db"))
    }

    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(3))?;
        let storage = Self {
            conn,
            clipboard_limit: CLIPBOARD_MAX_UNPINNED,
        };
        storage.init()?;
        Ok(storage)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.busy_timeout(Duration::from_secs(3))?;
        let storage = Self {
            conn,
            clipboard_limit: CLIPBOARD_MAX_UNPINNED,
        };
        storage.init()?;
        Ok(storage)
    }

    pub(super) fn init(&self) -> Result<()> {
        let auto_vacuum: i64 = self
            .conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
        let page_count: i64 = self.conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        self.conn.execute_batch(SCHEMA_SQL)?;
        if auto_vacuum == 0 && page_count > 0 {
            self.conn
                .execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")?;
        }
        self.conn.execute(
            "DELETE FROM frecency WHERE item_key GLOB 'util:copy:*'
             OR item_key GLOB 'util:secret:*' OR item_key GLOB 'plug:*' OR item_key GLOB 'script:*::arg=*'
             OR item_key GLOB ('quicklink:*' || char(31) || '*')
             OR (item_key GLOB 'ai:*' AND item_key NOT IN
                 ('ai:ask', 'ai:fix_grammar', 'ai:summarize_clipboard', 'ai:explain_code'))",
            [],
        )?;
        self.migrate_clipboard_history()?;
        self.seed_default_quicklinks()
    }

    fn migrate_clipboard_history(&self) -> Result<()> {
        let mut stmt = self.conn.prepare("PRAGMA table_info(clipboard_history)")?;
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<_, _>>()?;
        if !cols.iter().any(|c| c == "source_app") {
            self.conn.execute(
                "ALTER TABLE clipboard_history ADD COLUMN source_app TEXT",
                [],
            )?;
        }
        Ok(())
    }

    fn seed_default_quicklinks(&self) -> Result<()> {
        let tx = self.immediate_transaction()?;
        let seeded: Option<String> = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![DEFAULTS_SEEDED_KEY],
                |r| r.get(0),
            )
            .optional()?;
        if seeded.is_some() {
            tx.commit()?;
            return Ok(());
        }
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM quicklinks", [], |r| r.get(0))?;
        if count == 0 {
            let defaults = [
                (
                    "ql:gh",
                    "gh",
                    "GitHub Search",
                    "https://github.com/search?q={query}",
                ),
                (
                    "ql:g",
                    "g",
                    "Google Search",
                    "https://www.google.com/search?q={query}",
                ),
                (
                    "ql:mdn",
                    "mdn",
                    "MDN Web Docs",
                    "https://developer.mozilla.org/en-US/search?q={query}",
                ),
                (
                    "ql:crates",
                    "crates",
                    "crates.io",
                    "https://crates.io/search?q={query}",
                ),
            ];
            for (id, kw, name, tmpl) in defaults {
                tx.execute(
                    "INSERT OR IGNORE INTO quicklinks (id, keyword, name, template) VALUES (?1, ?2, ?3, ?4)",
                    params![id, kw, name, tmpl],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![DEFAULTS_SEEDED_KEY, "1"],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn journal_mode(&self) -> Result<String> {
        Ok(self
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))?)
    }

    pub fn reclaim_space(&self) -> Result<()> {
        self.conn.execute_batch("PRAGMA incremental_vacuum;")?;
        let _: Option<()> = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .optional()?;
        Ok(())
    }
}
