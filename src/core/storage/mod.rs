mod clipboard;
mod library;
mod plugin_entries;
mod retention;
mod schema;
#[cfg(test)]
mod tests;

pub use crate::core::types::{ClipboardEntry, CurrencyRate, HotkeyBinding, Quicklink, Snippet};
pub use crate::core::{
    decay_score, expand_quicklink, expand_snippet, now_epoch_secs, url_encode_component,
};
use anyhow::Result;
pub use plugin_entries::PluginEntry;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::HashMap;

pub const CLIPBOARD_MAX_UNPINNED: usize = 500;

// Execution IDs can carry arbitrary user text. Keep this policy shared by
// ranking and every write path, including direct storage callers.
pub(super) fn frecency_identity(id: &str) -> Option<&str> {
    if id.starts_with("util:copy:")
        || id.starts_with("util:secret:")
        || id.starts_with(crate::plugins::EPHEMERAL_PREFIX)
    {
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
    if let Some(rest) = id.strip_prefix("quicklink:") {
        let base_end = rest
            .find('\x1f')
            .map_or(id.len(), |pos| "quicklink:".len() + pos);
        return Some(&id[..base_end]);
    }
    Some(id)
}

pub struct Storage {
    conn: Connection,
    clipboard_limit: usize,
}

impl Storage {
    fn immediate_transaction(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.conn,
            TransactionBehavior::Immediate,
        )?)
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
}
