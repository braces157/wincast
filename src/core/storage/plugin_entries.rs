use anyhow::Result;
use rusqlite::params;

use super::Storage;

/// One saved line of a list plugin, such as a to-do or a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginEntry {
    pub id: i64,
    pub body: String,
    pub done: bool,
    pub created_at: i64,
}

impl Storage {
    /// Open entries first, then the newest.
    pub fn list_plugin_entries(&self, plugin: &str) -> Result<Vec<PluginEntry>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, body, done, created_at FROM plugin_entries WHERE plugin = ?1
             ORDER BY done ASC, id DESC LIMIT 500",
        )?;
        Ok(stmt
            .query_map(params![plugin], |r| {
                Ok(PluginEntry {
                    id: r.get(0)?,
                    body: r.get(1)?,
                    done: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub fn add_plugin_entry(&self, plugin: &str, body: &str, created_at: i64) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO plugin_entries (plugin, body, created_at) VALUES (?1, ?2, ?3)",
            params![plugin, body, created_at],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Moves `body` to the top of a most-recently-used list of at most `limit` lines.
    pub fn remember_plugin_entry(
        &self,
        plugin: &str,
        body: &str,
        used_at: i64,
        limit: usize,
    ) -> Result<()> {
        self.conn.execute(
            "DELETE FROM plugin_entries WHERE plugin = ?1 AND body = ?2",
            params![plugin, body],
        )?;
        self.add_plugin_entry(plugin, body, used_at)?;
        self.conn.execute(
            "DELETE FROM plugin_entries WHERE plugin = ?1 AND id NOT IN
             (SELECT id FROM plugin_entries WHERE plugin = ?1 ORDER BY id DESC LIMIT ?2)",
            params![plugin, limit as i64],
        )?;
        Ok(())
    }

    /// Flips an entry and returns its new state, or `None` when it no longer exists.
    pub fn toggle_plugin_entry(&self, plugin: &str, id: i64) -> Result<Option<bool>> {
        let changed = self.conn.execute(
            "UPDATE plugin_entries SET done = 1 - done WHERE plugin = ?1 AND id = ?2",
            params![plugin, id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(Some(self.conn.query_row(
            "SELECT done FROM plugin_entries WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )?))
    }

    pub fn delete_plugin_entry(&self, plugin: &str, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM plugin_entries WHERE plugin = ?1 AND id = ?2",
            params![plugin, id],
        )? > 0)
    }

    pub fn delete_done_plugin_entries(&self, plugin: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM plugin_entries WHERE plugin = ?1 AND done = 1",
            params![plugin],
        )?)
    }
}
