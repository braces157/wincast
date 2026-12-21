use super::{Storage, now_epoch_secs};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

impl Storage {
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
}

pub(super) fn prune_unpinned_clipboard_conn(
    conn: &Connection,
    max_unpinned: usize,
) -> Result<Vec<String>> {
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
