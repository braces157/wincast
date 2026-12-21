use super::{CurrencyRate, HotkeyBinding, Quicklink, Snippet, Storage};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

impl Storage {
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
