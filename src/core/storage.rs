use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::BaseDirs;
use rusqlite::{Connection, OptionalExtension, params};

use crate::core::make_preview;
pub use crate::core::types::{ClipboardEntry, CurrencyRate, HotkeyBinding, Quicklink, Snippet};
pub use crate::core::{
    decay_score, expand_quicklink, expand_snippet, now_epoch_secs, url_encode_component,
};

pub const CLIPBOARD_MAX_UNPINNED: usize = 500;

const SCHEMA_SQL: &str = "
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS frecency (
    item_key TEXT PRIMARY KEY, launches INTEGER NOT NULL, last_used_epoch INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS clipboard_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT, hash TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
    text_content TEXT, image_path TEXT, preview_text TEXT NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, last_copied_at INTEGER NOT NULL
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
        let storage = Self { conn, clipboard_limit: CLIPBOARD_MAX_UNPINNED };
        storage.init()?;
        Ok(storage)
    }

    pub fn open_in_memory() -> Result<Self> {
        let storage = Self { conn: Connection::open_in_memory()?, clipboard_limit: CLIPBOARD_MAX_UNPINNED };
        storage.init()?;
        Ok(storage)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute_batch(SCHEMA_SQL)?;
        self.seed_default_quicklinks()
    }

    fn seed_default_quicklinks(&self) -> Result<()> {
        let count: i64 = self.conn.query_row("SELECT COUNT(*) FROM quicklinks", [], |r| r.get(0))?;
        if count > 0 {
            return Ok(());
        }
        let defaults = [
            ("ql:gh", "gh", "GitHub Search", "https://github.com/search?q={query}"),
            ("ql:g", "g", "Google Search", "https://www.google.com/search?q={query}"),
            ("ql:mdn", "mdn", "MDN Web Docs", "https://developer.mozilla.org/en-US/search?q={query}"),
            ("ql:crates", "crates", "crates.io", "https://crates.io/search?q={query}"),
        ];
        for (id, kw, name, tmpl) in defaults {
            self.conn.execute(
                "INSERT OR IGNORE INTO quicklinks (id, keyword, name, template) VALUES (?1, ?2, ?3, ?4)",
                params![id, kw, name, tmpl],
            )?;
        }
        Ok(())
    }

    pub fn journal_mode(&self) -> Result<String> {
        Ok(self.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?)
    }

    pub fn record_launch(&self, item_key: &str) -> Result<()> {
        self.record_launch_at(item_key, now_epoch_secs())
    }

    pub fn record_launch_at(&self, item_key: &str, epoch_secs: i64) -> Result<()> {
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
        Ok(row.map(|(l, t)| decay_score(l, t, now_epoch)).unwrap_or(0.0))
    }

    pub fn all_frecency_scores(&self, now_epoch: i64) -> Result<HashMap<String, f64>> {
        let mut stmt = self.conn.prepare("SELECT item_key, launches, last_used_epoch FROM frecency")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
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

    pub fn upsert_clipboard_text_with_limit(&self, text: &str, max_unpinned: usize) -> Result<(i64, Vec<String>)> {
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
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        let preview = make_preview(text);
        self.conn.execute(
            "INSERT INTO clipboard_history (hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at)
             VALUES (?1, 'text', ?2, NULL, ?3, 0, ?4, ?4)
             ON CONFLICT(hash) DO UPDATE SET last_copied_at = excluded.last_copied_at",
            params![hash, text, preview, now],
        )?;
        let id: i64 = self.conn.query_row("SELECT id FROM clipboard_history WHERE hash = ?1", params![hash], |r| r.get(0))?;
        Ok((id, self.prune_unpinned_clipboard(max_unpinned.max(1))?))
    }

    pub fn upsert_clipboard_image(&self, hash: &str, image_path: &str, preview_text: &str) -> Result<(i64, Vec<String>)> {
        self.upsert_clipboard_image_with_limit(hash, image_path, preview_text, self.clipboard_limit)
    }

    pub fn upsert_clipboard_image_with_limit(
        &self,
        hash: &str,
        image_path: &str,
        preview_text: &str,
        max_unpinned: usize,
    ) -> Result<(i64, Vec<String>)> {
        let now = now_epoch_secs();
        self.conn.execute(
            "INSERT INTO clipboard_history (hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at)
             VALUES (?1, 'image', NULL, ?2, ?3, 0, ?4, ?4)
             ON CONFLICT(hash) DO UPDATE SET last_copied_at = excluded.last_copied_at, image_path = excluded.image_path",
            params![hash, image_path, preview_text, now],
        )?;
        let id: i64 = self.conn.query_row("SELECT id FROM clipboard_history WHERE hash = ?1", params![hash], |r| r.get(0))?;
        Ok((id, self.prune_unpinned_clipboard(max_unpinned.max(1))?))
    }

    pub fn prune_unpinned_clipboard(&self, max_unpinned: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, image_path FROM clipboard_history WHERE pinned = 0
             ORDER BY last_copied_at DESC, id DESC LIMIT -1 OFFSET ?1",
        )?;
        let rows: Vec<(i64, Option<String>)> = stmt
            .query_map(params![max_unpinned as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let mut removed = Vec::new();
        for (id, path) in rows {
            self.conn.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
            if let Some(p) = path {
                removed.push(p);
            }
        }
        Ok(removed)
    }

    pub fn clipboard_counts(&self) -> Result<(usize, usize)> {
        let total: i64 =
            self.conn.query_row("SELECT COUNT(*) FROM clipboard_history", [], |r| r.get(0))?;
        let pinned: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM clipboard_history WHERE pinned != 0",
            [],
            |r| r.get(0),
        )?;
        Ok((total.max(0) as usize, pinned.max(0) as usize))
    }

    pub fn list_clipboard(&self, limit: usize) -> Result<Vec<ClipboardEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at
             FROM clipboard_history ORDER BY pinned DESC, last_copied_at DESC, id DESC LIMIT ?1",
        )?;
        Ok(stmt.query_map(params![limit as i64], map_clip)?.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_clipboard(&self, id: i64) -> Result<Option<ClipboardEntry>> {
        Ok(self.conn.query_row(
            "SELECT id, hash, kind, text_content, image_path, preview_text, pinned, created_at, last_copied_at
             FROM clipboard_history WHERE id = ?1",
            params![id],
            map_clip,
        ).optional()?)
    }

    pub fn toggle_clipboard_pin(&self, id: i64) -> Result<bool> {
        self.conn.execute("UPDATE clipboard_history SET pinned = 1 - pinned WHERE id = ?1", params![id])?;
        let pinned: i64 = self.conn.query_row("SELECT pinned FROM clipboard_history WHERE id = ?1", params![id], |r| r.get(0))?;
        Ok(pinned != 0)
    }

    pub fn delete_clipboard(&self, id: i64) -> Result<Option<String>> {
        let img = self.conn
            .query_row("SELECT image_path FROM clipboard_history WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?.flatten();
        self.conn.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
        Ok(img)
    }

    pub fn clear_unpinned_clipboard(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT image_path FROM clipboard_history WHERE pinned = 0 AND image_path IS NOT NULL")?;
        let paths = stmt.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        self.conn.execute("DELETE FROM clipboard_history WHERE pinned = 0", [])?;
        Ok(paths)
    }

    pub fn clear_clipboard_history(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT image_path FROM clipboard_history WHERE image_path IS NOT NULL")?;
        let paths = stmt.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        self.conn.execute("DELETE FROM clipboard_history", [])?;
        Ok(paths)
    }

    pub fn list_quicklinks(&self) -> Result<Vec<Quicklink>> {
        let mut stmt = self.conn.prepare("SELECT id, keyword, name, template FROM quicklinks ORDER BY name ASC")?;
        Ok(stmt.query_map([], |r| Ok(Quicklink { id: r.get(0)?, keyword: r.get(1)?, name: r.get(2)?, template: r.get(3)? }))?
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
        self.conn.execute("DELETE FROM quicklinks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn list_snippets(&self) -> Result<Vec<Snippet>> {
        let mut stmt = self.conn.prepare("SELECT id, keyword, name, body FROM snippets ORDER BY name ASC")?;
        Ok(stmt.query_map([], |r| Ok(Snippet { id: r.get(0)?, keyword: r.get(1)?, name: r.get(2)?, body: r.get(3)? }))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn upsert_snippet(&self, s: &Snippet) -> Result<()> {
        self.conn.execute(
            "INSERT INTO snippets (id, keyword, name, body) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET keyword=excluded.keyword, name=excluded.name, body=excluded.body",
            params![s.id, s.keyword, s.name, s.body],
        )?;
        Ok(())
    }

    pub fn delete_snippet(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM snippets WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn export_snippets_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.list_snippets()?)?)
    }

    pub fn import_snippets_json(&self, json: &str) -> Result<usize> {
        let items: Vec<Snippet> = serde_json::from_str(json)?;
        for s in &items {
            self.upsert_snippet(s)?;
        }
        Ok(items.len())
    }

    pub fn list_hotkeys(&self) -> Result<Vec<HotkeyBinding>> {
        let mut stmt = self.conn.prepare("SELECT id, target_type, target_id, modifiers, vk, display FROM hotkeys ORDER BY id ASC")?;
        Ok(stmt.query_map([], |r| Ok(HotkeyBinding {
            id: r.get(0)?, target_type: r.get(1)?, target_id: r.get(2)?,
            modifiers: r.get(3)?, vk: r.get(4)?, display: r.get(5)?,
        }))?.collect::<std::result::Result<_, _>>()?)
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
        self.conn.execute("DELETE FROM hotkeys WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn upsert_currency_rate(&self, code: &str, rate_per_usd: f64, updated_at: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO currency_rates (code, rate_per_usd, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(code) DO UPDATE SET rate_per_usd=excluded.rate_per_usd, updated_at=excluded.updated_at",
            params![code.to_uppercase(), rate_per_usd, updated_at],
        )?;
        Ok(())
    }

    pub fn get_currency_rates(&self) -> Result<Vec<CurrencyRate>> {
        let mut stmt = self.conn.prepare("SELECT code, rate_per_usd, updated_at FROM currency_rates ORDER BY code ASC")?;
        Ok(stmt.query_map([], |r| Ok(CurrencyRate { code: r.get(0)?, rate_per_usd: r.get(1)?, updated_at: r.get(2)? }))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        Ok(())
    }
}

fn map_clip(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClipboardEntry> {
    Ok(ClipboardEntry {
        id: r.get(0)?, hash: r.get(1)?, kind: r.get(2)?, text_content: r.get(3)?,
        image_path: r.get(4)?, preview_text: r.get(5)?, pinned: r.get::<_, i64>(6)? != 0,
        created_at: r.get(7)?, last_copied_at: r.get(8)?,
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
        assert!(["gh", "g", "mdn"].iter().all(|kw| qls.iter().any(|q| q.keyword == *kw)));
        drop(storage);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frecency_decay_and_clipboard_dedup_pruning() {
        let s = Storage::open_in_memory().unwrap();
        let now = 1_700_000_000;
        for _ in 0..5 { s.record_launch_at("app:old", now - 60 * 86_400).unwrap(); }
        for _ in 0..2 { s.record_launch_at("app:recent", now - 3600).unwrap(); }
        assert!(s.frecency_score("app:recent", now).unwrap() > s.frecency_score("app:old", now).unwrap());

        let (pinned_id, _) = s.upsert_clipboard_text_at("keep pinned", 1).unwrap();
        assert!(s.toggle_clipboard_pin(pinned_id).unwrap());
        let (d1, _) = s.upsert_clipboard_text_at("dup", 10).unwrap();
        let (d2, _) = s.upsert_clipboard_text_at("dup", 999).unwrap();
        assert_eq!((d1, s.get_clipboard(d1).unwrap().unwrap().last_copied_at), (d2, 999));

        for i in 0..520 { s.upsert_clipboard_text_at(&format!("item {i}"), 1_000 + i as i64).unwrap(); }
        let all = s.list_clipboard(600).unwrap();
        assert_eq!(all.len(), CLIPBOARD_MAX_UNPINNED + 1);
        assert_eq!((all[0].id, all[0].pinned, all[1].text_content.as_deref()), (pinned_id, true, Some("item 519")));
    }

    #[test]
    fn quicklink_url_encoding_and_snippet_expansion_roundtrip() {
        let url = expand_quicklink("https://github.com/search?q={query}", "rust & slint/1.19 + c#");
        assert_eq!(url, "https://github.com/search?q=rust%20%26%20slint%2F1.19%20%2B%20c%23");

        let exp = expand_snippet("{date} {time} {datetime} clip={clipboard} id={uuid}", Some("ABC"));
        assert!(exp.contains("clip=ABC") && !exp.contains("{date}") && !exp.contains("{uuid}"));
        assert_eq!(exp.rsplit("id=").next().unwrap().len(), 36);

        let s = Storage::open_in_memory().unwrap();
        let snip = Snippet { id: "s1".into(), keyword: ";sig".into(), name: "Sig".into(), body: "Hi {date}".into() };
        s.upsert_snippet(&snip).unwrap();
        let s2 = Storage::open_in_memory().unwrap();
        assert_eq!(s2.import_snippets_json(&s.export_snippets_json().unwrap()).unwrap(), 1);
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
            s.upsert_clipboard_text_with_limit(&format!("t{i}"), 3).unwrap();
        }
        assert_eq!(s.list_clipboard(20).unwrap().len(), 4);

        s.set_clipboard_limit(2).unwrap();
        assert_eq!(s.clipboard_limit(), 2);
        assert_eq!(s.list_clipboard(20).unwrap().len(), 3);

        let cleared_imgs = s.clear_clipboard_history().unwrap();
        assert_eq!(cleared_imgs, vec!["pin.png".to_string()]);
        assert!(s.list_clipboard(20).unwrap().is_empty());
    }
}
