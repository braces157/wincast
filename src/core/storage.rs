use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use directories::BaseDirs;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use crate::core::make_preview;
pub use crate::core::types::{ClipboardEntry, CurrencyRate, HotkeyBinding, Quicklink, Snippet};
pub use crate::core::{
    decay_score, expand_quicklink, expand_snippet, now_epoch_secs, url_encode_component,
};

pub const CLIPBOARD_MAX_UNPINNED: usize = 500;
const CLIPBOARD_MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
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
";

// Execution IDs can carry arbitrary user text. Keep this policy shared by
// ranking and every write path, including direct storage callers.
pub(super) fn frecency_identity(id: &str) -> Option<&str> {
    if id.starts_with("util:copy:") || id.starts_with("util:secret:") {
        return None;
    }
    if id.starts_with("ai:ask:") {
        return Some("ai:ask");
    }
    if id.starts_with("ai:")
        && !matches!(
            id,
            "ai:ask" | "ai:fix_grammar" | "ai:summarize_clipboard" | "ai:explain_code"
        )
    {
        return None;
    }
    if id.starts_with("script:") {
        return Some(id.split_once("::arg=").map_or(id, |(base, _)| base));
    }
    Some(id)
}

struct ClipboardWrite<'a> {
    hash: &'a str,
    kind: &'static str,
    text: Option<&'a str>,
    image_path: Option<&'a str>,
    preview: &'a str,
    source_app: Option<&'a str>,
    now: i64,
}

pub struct Storage {
    conn: Connection,
    clipboard_limit: usize,
}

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

    fn immediate_transaction(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.conn,
            TransactionBehavior::Immediate,
        )?)
    }

    fn init(&self) -> Result<()> {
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
             OR item_key GLOB 'util:secret:*' OR item_key GLOB 'script:*::arg=*'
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

    pub fn record_launch(&self, item_key: &str) -> Result<()> {
        self.record_launch_at(item_key, now_epoch_secs())
    }

    pub fn record_launch_at(&self, item_key: &str, epoch_secs: i64) -> Result<()> {
        let Some(item_key) = frecency_identity(item_key) else {
            return Ok(());
        };
        self.conn.execute(
            "INSERT INTO frecency (item_key, launches, last_used_epoch) VALUES (?1, 1, ?2)
             ON CONFLICT(item_key) DO UPDATE SET launches = launches + 1, last_used_epoch = excluded.last_used_epoch",
            params![item_key, epoch_secs],
        )?;
        Ok(())
    }

    pub fn frecency_stats(&self, item_key: &str) -> Result<Option<(i64, i64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT launches, last_used_epoch FROM frecency WHERE item_key = ?1",
                params![item_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn frecency_score(&self, item_key: &str, now_epoch: i64) -> Result<f64> {
        let row = self.frecency_stats(item_key)?;
        Ok(row
            .map(|(l, t)| decay_score(l, t, now_epoch))
            .unwrap_or(0.0))
    }

    pub fn all_frecency_scores(&self, now_epoch: i64) -> Result<HashMap<String, f64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT item_key, launches, last_used_epoch FROM frecency")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (k, l, t) = row?;
            map.insert(k, decay_score(l, t, now_epoch));
        }
        Ok(map)
    }

    pub fn clear_frecency(&self) -> Result<()> {
        self.conn.execute("DELETE FROM frecency", [])?;
        Ok(())
    }

    pub fn clipboard_limit(&self) -> usize {
        self.clipboard_limit
    }

    pub fn set_clipboard_limit(&mut self, max_unpinned: usize) -> Result<Vec<String>> {
        self.clipboard_limit = max_unpinned.max(1);
        self.prune_unpinned_clipboard(self.clipboard_limit)
    }

    pub fn upsert_clipboard_text(&self, text: &str) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_text_at_with_limit(text, now_epoch_secs(), self.clipboard_limit)
    }

    pub fn upsert_clipboard_text_with_limit(
        &self,
        text: &str,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_text_at_with_limit(text, now_epoch_secs(), max_unpinned.max(1))
    }

    pub fn upsert_clipboard_text_at(&self, text: &str, now: i64) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_text_at_with_limit(text, now, self.clipboard_limit)
    }

    pub fn upsert_clipboard_text_at_with_limit(
        &self,
        text: &str,
        now: i64,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_text_internal(text, None, now, max_unpinned)
    }

    pub fn upsert_clipboard_text_with_source(
        &self,
        text: &str,
        source_app: Option<&str>,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_text_internal(text, source_app, now_epoch_secs(), max_unpinned)
    }

    fn upsert_clipboard_text_internal(
        &self,
        text: &str,
        source_app: Option<&str>,
        now: i64,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        let capped = truncate_clipboard_text(text);
        let hash = blake3::hash(capped.as_bytes()).to_hex().to_string();
        let preview = make_preview(capped);
        self.upsert_clipboard(
            ClipboardWrite {
                hash: &hash,
                kind: "text",
                text: Some(capped),
                image_path: None,
                preview: &preview,
                source_app,
                now,
            },
            max_unpinned,
        )
    }

    pub fn upsert_clipboard_image(
        &self,
        hash: &str,
        image_path: &str,
        preview_text: &str,
    ) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_image_with_limit(hash, image_path, preview_text, self.clipboard_limit)
    }

    pub fn upsert_clipboard_image_with_limit(
        &self,
        hash: &str,
        image_path: &str,
        preview_text: &str,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_image_with_source(hash, image_path, preview_text, None, max_unpinned)
    }

    pub fn upsert_clipboard_image_with_source(
        &self,
        hash: &str,
        image_path: &str,
        preview_text: &str,
        source_app: Option<&str>,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard(
            ClipboardWrite {
                hash,
                kind: "image",
                text: None,
                image_path: Some(image_path),
                preview: preview_text,
                source_app,
                now: now_epoch_secs(),
            },
            max_unpinned,
        )
    }

    pub fn upsert_clipboard_files_with_source(
        &self,
        hash: &str,
        paths: &[PathBuf],
        source_app: Option<&str>,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        let now = now_epoch_secs();
        let text_content = paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        let first_name = paths
            .first()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "Files".to_string());
        let preview_text = if paths.len() > 1 {
            format!("{first_name} (+{} more)", paths.len() - 1)
        } else {
            first_name
        };
        self.upsert_clipboard(
            ClipboardWrite {
                hash,
                kind: "files",
                text: Some(&text_content),
                image_path: None,
                preview: &preview_text,
                source_app,
                now,
            },
            max_unpinned,
        )
    }

    fn upsert_clipboard(
        &self,
        entry: ClipboardWrite<'_>,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        let tx = self.immediate_transaction()?;
        // New IDs win timestamp ties. Recopies keep their old ID, so only
        // those need to advance past the latest timestamp.
        let id = tx.query_row(
            "INSERT INTO clipboard_history (hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at, source_app)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6,
                 MAX(?6, COALESCE((SELECT MAX(last_copied_at) FROM clipboard_history), ?6)), ?7)
             ON CONFLICT(hash) DO UPDATE SET
                 last_copied_at = MAX(?6, (SELECT MAX(last_copied_at) FROM clipboard_history) + 1),
                 image_path = excluded.image_path,
                 text_content = excluded.text_content,
                 preview_text = CASE WHEN excluded.kind = 'files' THEN excluded.preview_text ELSE clipboard_history.preview_text END,
                 source_app = COALESCE(excluded.source_app, clipboard_history.source_app)
             RETURNING id",
            params![entry.hash, entry.kind, entry.text, entry.image_path, entry.preview, entry.now, entry.source_app],
            |r| r.get(0),
        )?;
        let removed = prune_unpinned_clipboard_conn(&tx, max_unpinned.max(1))?;
        tx.commit()?;
        Ok((id, removed))
    }

    pub fn touch_clipboard_entry(&self, id: i64) -> Result<()> {
        let now = now_epoch_secs();
        self.conn.execute(
            "UPDATE clipboard_history
             SET last_copied_at = MAX(?1, COALESCE((SELECT MAX(last_copied_at) FROM clipboard_history), 0) + 1)
             WHERE id = ?2",
            params![now, id],
        )?;
        Ok(())
    }

    pub fn prune_unpinned_clipboard(&self, max_unpinned: usize) -> Result<Vec<String>> {
        let tx = self.immediate_transaction()?;
        let removed = prune_unpinned_clipboard_conn(&tx, max_unpinned)?;
        tx.commit()?;
        Ok(removed)
    }

    pub fn prune_expired_clipboard(&self, retention_days: u32) -> Result<Vec<String>> {
        self.prune_expired_clipboard_at(retention_days, now_epoch_secs())
    }

    pub fn prune_expired_clipboard_at(&self, retention_days: u32, now: i64) -> Result<Vec<String>> {
        if retention_days == 0 {
            return Ok(Vec::new());
        }
        let cutoff = now.saturating_sub(i64::from(retention_days) * 86_400);
        let tx = self.immediate_transaction()?;
        let rows: Vec<(i64, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT id, image_path FROM clipboard_history WHERE pinned = 0 AND last_copied_at < ?1",
            )?;
            stmt.query_map(params![cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let mut removed = Vec::new();
        for (id, path) in rows {
            tx.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
            tx.execute(
                "DELETE FROM frecency WHERE item_key = ?1",
                params![format!("clip:{id}")],
            )?;
            if let Some(p) = path {
                removed.push(p);
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn prune_clipboard_images_to_budget(&self, max_bytes: u64) -> Result<Vec<String>> {
        if max_bytes == 0 {
            return Ok(Vec::new());
        }
        let tx = self.immediate_transaction()?;
        let rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, image_path FROM clipboard_history
                 WHERE pinned = 0 AND kind = 'image' AND image_path IS NOT NULL
                 ORDER BY last_copied_at DESC, id DESC",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let mut total: u64 = 0;
        let mut kept: usize = 0;
        let mut over_budget = false;
        let mut removed = Vec::new();
        for (id, path) in rows {
            let size = match std::fs::metadata(&path) {
                Ok(metadata) => metadata.len(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    tx.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
                    tx.execute(
                        "DELETE FROM frecency WHERE item_key = ?1",
                        params![format!("clip:{id}")],
                    )?;
                    removed.push(path);
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            if over_budget || (kept > 0 && total.saturating_add(size) > max_bytes) {
                over_budget = true;
                tx.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
                tx.execute(
                    "DELETE FROM frecency WHERE item_key = ?1",
                    params![format!("clip:{id}")],
                )?;
                removed.push(path);
            } else {
                total = total.saturating_add(size);
                kept += 1;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn clipboard_counts(&self) -> Result<(usize, usize)> {
        let total: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM clipboard_history", [], |r| r.get(0))?;
        let pinned: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM clipboard_history WHERE pinned != 0",
            [],
            |r| r.get(0),
        )?;
        Ok((total.max(0) as usize, pinned.max(0) as usize))
    }

    pub fn list_clipboard(&self, limit: usize) -> Result<Vec<ClipboardEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at, source_app
             FROM clipboard_history ORDER BY pinned DESC, last_copied_at DESC, id DESC LIMIT ?1",
        )?;
        Ok(stmt
            .query_map(params![limit as i64], map_clip)?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn list_clipboard_summaries(&self, limit: usize) -> Result<Vec<ClipboardEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, hash, kind,
                    CASE WHEN LENGTH(text_content) > 512 THEN SUBSTR(text_content, 1, 512) ELSE text_content END,
                    image_path, preview_text, pinned, created_at, last_copied_at, source_app
             FROM clipboard_history ORDER BY pinned DESC, last_copied_at DESC, id DESC LIMIT ?1",
        )?;
        Ok(stmt
            .query_map(params![limit as i64], map_clip)?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn search_clipboard(&self, query: &str, limit: usize) -> Result<Vec<ClipboardEntry>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_clipboard(limit);
        }
        let pattern = format!("%{}%", escape_sql_like(trimmed));
        let mut stmt = self.conn.prepare(
            "SELECT id, hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at, source_app
             FROM clipboard_history
             WHERE LOWER(preview_text) LIKE LOWER(?1) ESCAPE '\\'
                OR LOWER(COALESCE(text_content, '')) LIKE LOWER(?1) ESCAPE '\\'
                OR LOWER(COALESCE(source_app, '')) LIKE LOWER(?1) ESCAPE '\\'
             ORDER BY pinned DESC, last_copied_at DESC, id DESC
             LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![pattern, limit as i64], map_clip)?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn search_clipboard_summaries(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ClipboardEntry>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_clipboard_summaries(limit);
        }
        let pattern = format!("%{}%", escape_sql_like(trimmed));
        let mut stmt = self.conn.prepare(
            "SELECT id, hash, kind,
                    CASE WHEN LENGTH(text_content) > 512 THEN SUBSTR(text_content, 1, 512) ELSE text_content END,
                    image_path, preview_text, pinned, created_at, last_copied_at, source_app
             FROM clipboard_history
             WHERE LOWER(preview_text) LIKE LOWER(?1) ESCAPE '\\'
                OR LOWER(COALESCE(text_content, '')) LIKE LOWER(?1) ESCAPE '\\'
                OR LOWER(COALESCE(source_app, '')) LIKE LOWER(?1) ESCAPE '\\'
             ORDER BY pinned DESC, last_copied_at DESC, id DESC
             LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![pattern, limit as i64], map_clip)?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn cleanup_orphaned_clipboard_images(&self, dir: &Path) -> Result<usize> {
        self.cleanup_orphaned_clipboard_images_older_than(dir, Duration::ZERO)
    }

    pub fn cleanup_orphaned_clipboard_images_older_than(
        &self,
        dir: &Path,
        min_age: Duration,
    ) -> Result<usize> {
        if !dir.exists() {
            return Ok(0);
        }
        let referenced: HashSet<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT image_path FROM clipboard_history WHERE image_path IS NOT NULL")?;
            let mut referenced = HashSet::new();
            for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                let stored_path = row?;
                if let Some(name) = Path::new(&stored_path).file_name() {
                    referenced.insert(name.to_string_lossy().to_ascii_lowercase());
                }
            }
            referenced
        };
        let now = SystemTime::now();
        let mut removed = 0usize;
        for entry in std::fs::read_dir(dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let metadata = match std::fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            if !metadata.is_file() {
                continue;
            }
            let is_png = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("png"));
            if !is_png {
                continue;
            }
            let name_lower = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if referenced.contains(&name_lower) {
                continue;
            }
            if !min_age.is_zero() {
                let Ok(modified) = metadata.modified() else {
                    continue;
                };
                let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
                if age < min_age {
                    continue;
                }
            }
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn get_clipboard(&self, id: i64) -> Result<Option<ClipboardEntry>> {
        Ok(self.conn.query_row(
            "SELECT id, hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at, source_app
             FROM clipboard_history WHERE id = ?1",
            params![id],
            map_clip,
        ).optional()?)
    }

    pub fn toggle_clipboard_pin(&self, id: i64) -> Result<bool> {
        self.conn.execute(
            "UPDATE clipboard_history SET pinned = 1 - pinned WHERE id = ?1",
            params![id],
        )?;
        let pinned: i64 = self.conn.query_row(
            "SELECT pinned FROM clipboard_history WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        Ok(pinned != 0)
    }

    pub fn delete_clipboard(&self, id: i64) -> Result<Option<String>> {
        let tx = self.immediate_transaction()?;
        let img = tx
            .query_row(
                "SELECT image_path FROM clipboard_history WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        tx.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM frecency WHERE item_key = ?1",
            params![format!("clip:{id}")],
        )?;
        tx.commit()?;
        Ok(img)
    }

    pub fn clear_unpinned_clipboard(&self) -> Result<Vec<String>> {
        let tx = self.immediate_transaction()?;
        let paths = {
            let mut stmt = tx.prepare(
                "SELECT image_path FROM clipboard_history WHERE pinned = 0 AND image_path IS NOT NULL",
            )?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<String>, _>>()?
        };
        tx.execute(
            "DELETE FROM frecency WHERE item_key IN
                (SELECT 'clip:' || id FROM clipboard_history WHERE pinned = 0)",
            [],
        )?;
        tx.execute("DELETE FROM clipboard_history WHERE pinned = 0", [])?;
        tx.commit()?;
        Ok(paths)
    }

    pub fn clear_clipboard_history(&self) -> Result<Vec<String>> {
        let tx = self.immediate_transaction()?;
        let paths = {
            let mut stmt = tx
                .prepare("SELECT image_path FROM clipboard_history WHERE image_path IS NOT NULL")?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<String>, _>>()?
        };
        tx.execute("DELETE FROM frecency WHERE item_key LIKE 'clip:%'", [])?;
        tx.execute("DELETE FROM clipboard_history", [])?;
        tx.commit()?;
        Ok(paths)
    }

    pub fn list_quicklinks(&self) -> Result<Vec<Quicklink>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, keyword, name, template FROM quicklinks ORDER BY name ASC")?;
        Ok(stmt
            .query_map([], |r| {
                Ok(Quicklink {
                    id: r.get(0)?,
                    keyword: r.get(1)?,
                    name: r.get(2)?,
                    template: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn upsert_quicklink(&self, q: &Quicklink) -> Result<()> {
        self.conn.execute(
            "INSERT INTO quicklinks (id, keyword, name, template) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET keyword=excluded.keyword, name=excluded.name, template=excluded.template",
            params![q.id, q.keyword, q.name, q.template],
        )?;
        Ok(())
    }

    pub fn delete_quicklink(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM quicklinks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn list_snippets(&self) -> Result<Vec<Snippet>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, keyword, name, body FROM snippets ORDER BY name ASC")?;
        Ok(stmt
            .query_map([], |r| {
                Ok(Snippet {
                    id: r.get(0)?,
                    keyword: r.get(1)?,
                    name: r.get(2)?,
                    body: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn upsert_snippet(&self, s: &Snippet) -> Result<()> {
        Self::write_snippet(&self.conn, s)
    }

    fn write_snippet(conn: &Connection, s: &Snippet) -> Result<()> {
        conn.execute(
            "INSERT INTO snippets (id, keyword, name, body) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET keyword=excluded.keyword, name=excluded.name, body=excluded.body",
            params![s.id, s.keyword, s.name, s.body],
        )?;
        Ok(())
    }

    pub fn delete_snippet(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM snippets WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn export_snippets_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.list_snippets()?)?)
    }

    pub fn import_snippets_json(&self, json: &str) -> Result<usize> {
        let items: Vec<Snippet> = serde_json::from_str(json)?;
        let tx = self.immediate_transaction()?;
        for s in &items {
            Self::write_snippet(&tx, s)?;
        }
        tx.commit()?;
        Ok(items.len())
    }

    pub fn list_hotkeys(&self) -> Result<Vec<HotkeyBinding>> {
        let mut stmt = self.conn.prepare("SELECT id, target_type, target_id, modifiers, vk, display FROM hotkeys ORDER BY id ASC")?;
        Ok(stmt
            .query_map([], |r| {
                Ok(HotkeyBinding {
                    id: r.get(0)?,
                    target_type: r.get(1)?,
                    target_id: r.get(2)?,
                    modifiers: r.get(3)?,
                    vk: r.get(4)?,
                    display: r.get(5)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn upsert_hotkey(&self, b: &HotkeyBinding) -> Result<()> {
        self.conn.execute(
            "INSERT INTO hotkeys (id, target_type, target_id, modifiers, vk, display) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET target_type=excluded.target_type, target_id=excluded.target_id,
                 modifiers=excluded.modifiers, vk=excluded.vk, display=excluded.display",
            params![b.id, b.target_type, b.target_id, b.modifiers, b.vk, b.display],
        )?;
        Ok(())
    }

    pub fn delete_hotkey(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM hotkeys WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn upsert_currency_rate(
        &self,
        code: &str,
        rate_per_usd: f64,
        updated_at: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO currency_rates (code, rate_per_usd, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(code) DO UPDATE SET rate_per_usd=excluded.rate_per_usd, updated_at=excluded.updated_at",
            params![code.to_uppercase(), rate_per_usd, updated_at],
        )?;
        Ok(())
    }

    pub fn upsert_currency_rates_batch(
        &self,
        rates: &[(&str, f64)],
        fetched_at: i64,
    ) -> Result<()> {
        let tx = self.immediate_transaction()?;
        for &(code, rate_per_usd) in rates {
            tx.execute(
                "INSERT INTO currency_rates (code, rate_per_usd, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(code) DO UPDATE SET rate_per_usd=excluded.rate_per_usd, updated_at=excluded.updated_at",
                params![code.to_uppercase(), rate_per_usd, fetched_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_currency_rates(&self) -> Result<Vec<CurrencyRate>> {
        let mut stmt = self.conn.prepare(
            "SELECT code, rate_per_usd, updated_at FROM currency_rates ORDER BY code ASC",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok(CurrencyRate {
                    code: r.get(0)?,
                    rate_per_usd: r.get(1)?,
                    updated_at: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_hotkey_for_target(
        &self,
        target_type: &str,
        target_id: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT display FROM hotkeys WHERE target_type = ?1 AND target_id = ?2 ORDER BY id ASC LIMIT 1",
                params![target_type, target_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn get_hotkey_id_for_target(
        &self,
        target_type: &str,
        target_id: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM hotkeys WHERE target_type = ?1 AND target_id = ?2 ORDER BY id ASC LIMIT 1",
                params![target_type, target_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn set_settings(&self, entries: &[(&str, &str)]) -> Result<()> {
        let tx = self.immediate_transaction()?;
        for &(key, value) in entries {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        Ok(())
    }
}

fn prune_unpinned_clipboard_conn(conn: &Connection, max_unpinned: usize) -> Result<Vec<String>> {
    let rows: Vec<(i64, Option<String>)> = {
        let mut stmt = conn.prepare(
            "SELECT id, image_path FROM clipboard_history WHERE pinned = 0
             ORDER BY last_copied_at DESC, id DESC LIMIT -1 OFFSET ?1",
        )?;
        stmt.query_map(params![max_unpinned as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mut removed = Vec::new();
    for (id, path) in rows {
        conn.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
        conn.execute(
            "DELETE FROM frecency WHERE item_key = ?1",
            params![format!("clip:{id}")],
        )?;
        if let Some(p) = path {
            removed.push(p);
        }
    }
    Ok(removed)
}

fn truncate_clipboard_text(text: &str) -> &str {
    if text.len() <= CLIPBOARD_MAX_TEXT_BYTES {
        return text;
    }
    let mut end = CLIPBOARD_MAX_TEXT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn escape_sql_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn map_clip(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipboardEntry> {
    Ok(ClipboardEntry {
        id: r.get(0)?,
        hash: r.get(1)?,
        kind: r.get(2)?,
        text_content: r.get(3)?,
        image_path: r.get(4)?,
        preview_text: r.get(5)?,
        pinned: r.get::<_, i64>(6)? != 0,
        created_at: r.get(7)?,
        last_copied_at: r.get(8)?,
        source_app: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wal_mode_and_default_quicklinks() {
        let dir = std::env::temp_dir().join(format!("wincast_wal_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("test.db");
        let _ = std::fs::remove_file(&db);
        let storage = Storage::open(&db).unwrap();
        assert_eq!(storage.journal_mode().unwrap().to_lowercase(), "wal");
        let qls = storage.list_quicklinks().unwrap();
        assert!(
            ["gh", "g", "mdn"]
                .iter()
                .all(|kw| qls.iter().any(|q| q.keyword == *kw))
        );
        drop(storage);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_scrubs_legacy_payloads_and_direct_writes_are_safe() {
        let s = Storage::open_in_memory().unwrap();
        for key in [
            "util:copy:Password1!",
            "util:secret:private",
            "ai:ask:private",
            "script:x::arg=private",
        ] {
            s.conn
                .execute("INSERT INTO frecency VALUES (?1, 1, 100)", [key])
                .unwrap();
            s.record_launch_at(key, 101).unwrap();
        }
        s.record_launch_at("app:keep", 101).unwrap();
        s.init().unwrap();
        let scores = s.all_frecency_scores(101).unwrap();
        assert_eq!(scores.len(), 3);
        for key in ["app:keep", "ai:ask", "script:x"] {
            assert_eq!(scores[key], 1.0);
        }
    }

    #[test]
    fn same_second_recopy_then_new_item_retains_newest() {
        let s = Storage::open_in_memory().unwrap();
        let now = now_epoch_secs() + 60;
        let text = |value| {
            s.upsert_clipboard_text_at_with_limit(value, now, 1)
                .unwrap()
                .0
        };
        let first = text("a");
        assert_eq!(text("a"), first);
        let newest = text("b");
        assert_eq!(s.list_clipboard(1).unwrap()[0].id, newest);
        assert!(s.get_clipboard(first).unwrap().is_none());
        assert_eq!(text("b"), newest);
        let image = || {
            s.upsert_clipboard_image_with_limit("img", "img.png", "preview", 1)
                .unwrap()
                .0
        };
        let image_id = image();
        assert_eq!(s.list_clipboard(1).unwrap()[0].id, image_id);
        assert_eq!(image(), image_id);
        let files = || {
            s.upsert_clipboard_files_with_source("paths", &[PathBuf::from("a")], None, 1)
                .unwrap()
        };
        let (file_id, removed) = files();
        assert_eq!(removed, ["img.png"]);
        assert_eq!(files().0, file_id);
        let last = text("c");
        assert_eq!(s.list_clipboard(1).unwrap()[0].id, last);
    }

    #[test]
    fn frecency_decay_and_clipboard_dedup_pruning() {
        let s = Storage::open_in_memory().unwrap();
        let now = 1_700_000_000;
        for _ in 0..5 {
            s.record_launch_at("app:old", now - 60 * 86_400).unwrap();
        }
        for _ in 0..2 {
            s.record_launch_at("app:recent", now - 3600).unwrap();
        }
        assert!(
            s.frecency_score("app:recent", now).unwrap()
                > s.frecency_score("app:old", now).unwrap()
        );

        let (pinned_id, _) = s.upsert_clipboard_text_at("keep pinned", 1).unwrap();
        assert!(s.toggle_clipboard_pin(pinned_id).unwrap());
        let (d1, _) = s.upsert_clipboard_text_at("dup", 10).unwrap();
        let (d2, _) = s.upsert_clipboard_text_at("dup", 999).unwrap();
        assert_eq!(
            (d1, s.get_clipboard(d1).unwrap().unwrap().last_copied_at),
            (d2, 999)
        );

        for i in 0..520 {
            s.upsert_clipboard_text_at(&format!("item {i}"), 1_000 + i as i64)
                .unwrap();
        }
        let all = s.list_clipboard(600).unwrap();
        assert_eq!(all.len(), CLIPBOARD_MAX_UNPINNED + 1);
        assert_eq!(
            (all[0].id, all[0].pinned, all[1].text_content.as_deref()),
            (pinned_id, true, Some("item 519"))
        );
    }

    #[test]
    fn snippet_import_rolls_back_on_second_insert_failure() {
        let s = Storage::open_in_memory().unwrap();
        s.conn
            .execute_batch(
                "CREATE TRIGGER fail_second BEFORE INSERT ON snippets WHEN NEW.id = 'second'
             BEGIN SELECT RAISE(ABORT, 'second insert failed'); END;",
            )
            .unwrap();
        let result = s.import_snippets_json(
            r#"[
            {"id":"first","keyword":"a","name":"First","body":"one"},
            {"id":"second","keyword":"b","name":"Second","body":"two"}
        ]"#,
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("second insert failed")
        );
        assert!(s.list_snippets().unwrap().is_empty());
    }

    #[test]
    fn quicklink_url_encoding_and_snippet_expansion_roundtrip() {
        let url = expand_quicklink(
            "https://github.com/search?q={query}",
            "rust & slint/1.19 + c#",
        );
        assert_eq!(
            url,
            "https://github.com/search?q=rust%20%26%20slint%2F1.19%20%2B%20c%23"
        );

        let exp = expand_snippet(
            "{date} {time} {datetime} clip={clipboard} id={uuid}",
            Some("ABC"),
        );
        assert!(exp.contains("clip=ABC") && !exp.contains("{date}") && !exp.contains("{uuid}"));
        assert_eq!(exp.rsplit("id=").next().unwrap().len(), 36);

        let s = Storage::open_in_memory().unwrap();
        let snip = Snippet {
            id: "s1".into(),
            keyword: ";sig".into(),
            name: "Sig".into(),
            body: "Hi {date}".into(),
        };
        s.upsert_snippet(&snip).unwrap();
        let s2 = Storage::open_in_memory().unwrap();
        assert_eq!(
            s2.import_snippets_json(&s.export_snippets_json().unwrap())
                .unwrap(),
            1
        );
        assert_eq!(s2.list_snippets().unwrap(), vec![snip]);
    }

    #[test]
    fn settings_delete_clear_frecency_and_dynamic_clipboard_limit() {
        let mut s = Storage::open_in_memory().unwrap();
        s.set_setting("k1", "v1").unwrap();
        assert_eq!(s.get_setting("k1").unwrap().as_deref(), Some("v1"));
        s.delete_setting("k1").unwrap();
        assert_eq!(s.get_setting("k1").unwrap(), None);

        s.record_launch_at("app:a", 1_700_000_000).unwrap();
        assert!(!s.all_frecency_scores(1_700_000_000).unwrap().is_empty());
        s.clear_frecency().unwrap();
        assert!(s.all_frecency_scores(1_700_000_000).unwrap().is_empty());

        let (pin_id, _) = s.upsert_clipboard_image("h_pin", "pin.png", "Pin").unwrap();
        s.toggle_clipboard_pin(pin_id).unwrap();
        for i in 0..5 {
            s.upsert_clipboard_text_with_limit(&format!("t{i}"), 3)
                .unwrap();
        }
        assert_eq!(s.list_clipboard(20).unwrap().len(), 4);

        s.set_clipboard_limit(2).unwrap();
        assert_eq!(s.clipboard_limit(), 2);
        assert_eq!(s.list_clipboard(20).unwrap().len(), 3);

        let cleared_imgs = s.clear_clipboard_history().unwrap();
        assert_eq!(cleared_imgs, vec!["pin.png".to_string()]);
        assert!(s.list_clipboard(20).unwrap().is_empty());
    }

    #[test]
    fn clipboard_source_app_migration_files_search_touch_and_orphan_cleanup() {
        let dir = std::env::temp_dir().join(format!("wincast_clip_mig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("legacy.db");

        // Create legacy table without source_app column.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE clipboard_history (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, hash TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
                    text_content TEXT, image_path TEXT, preview_text TEXT NOT NULL,
                    pinned INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, last_copied_at INTEGER NOT NULL
                );
                INSERT INTO clipboard_history (hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at)
                VALUES ('legacy1', 'text', 'old value', NULL, 'old value', 0, 100, 100);",
            )
            .unwrap();
        }

        // Opening Storage should migrate cleanly and preserve existing rows.
        let s = Storage::open(&db).unwrap();
        let migrated = s.list_clipboard(10).unwrap();
        assert_eq!(migrated.len(), 1);
        assert_eq!(migrated[0].source_app, None);

        // Upsert text, image, and files with source_app.
        let (t_id, _) = s
            .upsert_clipboard_text_with_source("100% pure_rust snippet", Some("Code"), 50)
            .unwrap();
        assert_eq!(
            s.get_clipboard(t_id)
                .unwrap()
                .unwrap()
                .source_app
                .as_deref(),
            Some("Code")
        );

        let keep_png = dir.join("keep.png");
        let orphan_png = dir.join("orphan.png");
        let note_txt = dir.join("readme.txt");
        std::fs::write(&keep_png, b"png").unwrap();
        std::fs::write(&orphan_png, b"png").unwrap();
        std::fs::write(&note_txt, b"txt").unwrap();

        let (img_id, _) = s
            .upsert_clipboard_image_with_source(
                "img_h1",
                &keep_png.to_string_lossy(),
                "Image 100x100",
                Some("SnippingTool"),
                50,
            )
            .unwrap();
        assert_eq!(
            s.get_clipboard(img_id)
                .unwrap()
                .unwrap()
                .source_app
                .as_deref(),
            Some("SnippingTool")
        );

        let (f1_id, _) = s
            .upsert_clipboard_files_with_source(
                "files_h1",
                &[PathBuf::from(r"C:\Docs\report.pdf")],
                Some("Explorer"),
                50,
            )
            .unwrap();
        let f1 = s.get_clipboard(f1_id).unwrap().unwrap();
        assert_eq!(f1.kind, "files");
        assert_eq!(f1.preview_text, "report.pdf");
        assert_eq!(f1.text_content.as_deref(), Some(r"C:\Docs\report.pdf"));

        let (f2_id, _) = s
            .upsert_clipboard_files_with_source(
                "files_h2",
                &[
                    PathBuf::from(r"C:\Docs\a.txt"),
                    PathBuf::from(r"C:\Docs\b.txt"),
                    PathBuf::from(r"C:\Docs\c.txt"),
                ],
                Some("Explorer"),
                50,
            )
            .unwrap();
        let f2 = s.get_clipboard(f2_id).unwrap().unwrap();
        assert_eq!(f2.preview_text, "a.txt (+2 more)");

        // Touch bumps last_copied_at.
        let legacy_id = migrated[0].id;
        s.touch_clipboard_entry(legacy_id).unwrap();
        assert!(s.get_clipboard(legacy_id).unwrap().unwrap().last_copied_at > 100);

        // SQLite search_clipboard matches text, source_app, and escapes % / _.
        assert_eq!(s.search_clipboard("", 50).unwrap().len(), 5);
        let by_app = s.search_clipboard("snippingtool", 50).unwrap();
        assert_eq!(by_app.len(), 1);
        assert_eq!(by_app[0].id, img_id);
        let escaped = s.search_clipboard("100% pure_rust", 50).unwrap();
        assert_eq!(escaped.len(), 1);
        assert_eq!(escaped[0].id, t_id);
        assert!(s.search_clipboard("100X pureXrust", 50).unwrap().is_empty());

        // Orphan image cleanup deletes only unreferenced .png files.
        let removed = s.cleanup_orphaned_clipboard_images(&dir).unwrap();
        assert_eq!(removed, 1);
        assert!(keep_png.exists());
        assert!(!orphan_png.exists());
        assert!(note_txt.exists());

        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_expired_clipboard_at_respects_ttl_and_pins() {
        let s = Storage::open_in_memory().unwrap();
        let now = 1_700_000_000i64;
        let day = 86_400i64;

        let (old_text_id, _) = s
            .upsert_clipboard_text_at("old text", now - 40 * day)
            .unwrap();
        let (recent_text_id, _) = s
            .upsert_clipboard_text_at("recent text", now - 5 * day)
            .unwrap();
        let (old_pinned_id, _) = s
            .upsert_clipboard_text_at("old pinned", now - 90 * day)
            .unwrap();
        assert!(s.toggle_clipboard_pin(old_pinned_id).unwrap());

        // Insert an old unpinned image and a recent unpinned image with explicit timestamps.
        let (old_img_id, _) = s
            .upsert_clipboard_image("img_old", "old_expired.png", "Old img")
            .unwrap();
        s.conn
            .execute(
                "UPDATE clipboard_history SET last_copied_at = ?1 WHERE id = ?2",
                params![now - 31 * day, old_img_id],
            )
            .unwrap();
        let (recent_img_id, _) = s
            .upsert_clipboard_image("img_new", "recent.png", "Recent img")
            .unwrap();
        s.conn
            .execute(
                "UPDATE clipboard_history SET last_copied_at = ?1 WHERE id = ?2",
                params![now - 10 * day, recent_img_id],
            )
            .unwrap();

        // retention_days == 0 disables expiration.
        assert!(s.prune_expired_clipboard_at(0, now).unwrap().is_empty());
        assert_eq!(s.list_clipboard(20).unwrap().len(), 5);

        let pruned_paths = s.prune_expired_clipboard_at(30, now).unwrap();
        assert_eq!(pruned_paths, vec!["old_expired.png".to_string()]);
        assert!(s.get_clipboard(old_text_id).unwrap().is_none());
        assert!(s.get_clipboard(old_img_id).unwrap().is_none());
        assert!(s.get_clipboard(recent_text_id).unwrap().is_some());
        assert!(s.get_clipboard(recent_img_id).unwrap().is_some());
        assert!(s.get_clipboard(old_pinned_id).unwrap().is_some());
    }

    #[test]
    fn prune_clipboard_images_to_budget_prunes_oldest_unpinned_only() {
        let dir = std::env::temp_dir().join(format!("wincast_img_budget_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let p_pinned = dir.join("pinned.png");
        let p1 = dir.join("img1_oldest.png");
        let p2 = dir.join("img2_mid.png");
        let p3 = dir.join("img3_newest.png");
        std::fs::write(&p_pinned, vec![0u8; 500]).unwrap();
        std::fs::write(&p1, vec![1u8; 400]).unwrap();
        std::fs::write(&p2, vec![2u8; 400]).unwrap();
        std::fs::write(&p3, vec![3u8; 400]).unwrap();

        let s = Storage::open_in_memory().unwrap();
        let (pin_id, _) = s
            .upsert_clipboard_image("hp", &p_pinned.to_string_lossy(), "Pinned")
            .unwrap();
        assert!(s.toggle_clipboard_pin(pin_id).unwrap());

        let (id1, _) = s
            .upsert_clipboard_image("h1", &p1.to_string_lossy(), "Img 1")
            .unwrap();
        let (id2, _) = s
            .upsert_clipboard_image("h2", &p2.to_string_lossy(), "Img 2")
            .unwrap();
        let (id3, _) = s
            .upsert_clipboard_image("h3", &p3.to_string_lossy(), "Img 3")
            .unwrap();
        s.conn
            .execute(
                "UPDATE clipboard_history SET last_copied_at = 100 WHERE id = ?1",
                params![id1],
            )
            .unwrap();
        s.conn
            .execute(
                "UPDATE clipboard_history SET last_copied_at = 200 WHERE id = ?1",
                params![id2],
            )
            .unwrap();
        s.conn
            .execute(
                "UPDATE clipboard_history SET last_copied_at = 300 WHERE id = ?1",
                params![id3],
            )
            .unwrap();

        // max_bytes == 0 disables pruning.
        assert!(s.prune_clipboard_images_to_budget(0).unwrap().is_empty());

        // Budget 900 bytes keeps newest two unpinned images (400 + 400 = 800 <= 900) and prunes oldest (img1).
        let removed = s.prune_clipboard_images_to_budget(900).unwrap();
        assert_eq!(removed, vec![p1.to_string_lossy().into_owned()]);
        assert!(s.get_clipboard(id1).unwrap().is_none());
        assert!(s.get_clipboard(id2).unwrap().is_some());
        assert!(s.get_clipboard(id3).unwrap().is_some());
        assert!(s.get_clipboard(pin_id).unwrap().is_some());

        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_vacuum_incremental_and_reclaim_space() {
        let dir = std::env::temp_dir().join(format!("wincast_vacuum_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // New database gets auto_vacuum = 2 (INCREMENTAL).
        let fresh_db = dir.join("fresh.db");
        let fresh = Storage::open(&fresh_db).unwrap();
        let av_fresh: i64 = fresh
            .conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap();
        assert_eq!(av_fresh, 2);
        fresh.reclaim_space().unwrap();
        drop(fresh);

        // Existing legacy database with auto_vacuum = 0 (NONE) is upgraded to 2 (INCREMENTAL).
        let legacy_db = dir.join("legacy.db");
        {
            let conn = Connection::open(&legacy_db).unwrap();
            conn.execute_batch(
                "PRAGMA auto_vacuum = NONE;
                 CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO settings (key, value) VALUES ('k', 'v');",
            )
            .unwrap();
            let av_before: i64 = conn
                .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
                .unwrap();
            assert_eq!(av_before, 0);
        }

        let upgraded = Storage::open(&legacy_db).unwrap();
        let av_after: i64 = upgraded
            .conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap();
        assert_eq!(av_after, 2);
        upgraded.reclaim_space().unwrap();
        assert_eq!(upgraded.get_setting("k").unwrap().as_deref(), Some("v"));

        drop(upgraded);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
