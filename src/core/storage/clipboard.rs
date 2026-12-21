use super::retention::prune_unpinned_clipboard_conn;
use super::{ClipboardEntry, Storage, now_epoch_secs};
use crate::core::make_preview;
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use std::path::PathBuf;

const CLIPBOARD_MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;

struct ClipboardWrite<'a> {
    hash: &'a str,
    kind: &'static str,
    text: Option<&'a str>,
    image_path: Option<&'a str>,
    preview: &'a str,
    source_app: Option<&'a str>,
    now: i64,
}

impl Storage {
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
        self.upsert_clipboard_text_at_with_limit(text, now_epoch_secs(), max_unpinned)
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
                 kind = excluded.kind,
                 image_path = excluded.image_path,
                 text_content = excluded.text_content,
                 preview_text = CASE WHEN excluded.kind = 'files' OR clipboard_history.kind != excluded.kind THEN excluded.preview_text ELSE clipboard_history.preview_text END,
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
