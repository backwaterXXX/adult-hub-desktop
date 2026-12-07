//! Key/value settings, HTTP consent, hidden channels and tag filters.

use crate::{LocalStore, Result, StorageError};
use rusqlite::{Connection, params};

impl LocalStore {
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn()?;
        Self::get_setting_on(&conn, key)
    }
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn()?;
        Self::set_setting_on(&conn, key, value)
    }
    pub fn remove_setting(&self, key: &str) -> Result<()> {
        let conn = self.conn()?;
        conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        Ok(())
    }
    /// Reads a setting while the caller already holds the store connection, so
    /// a read-modify-write sequence can run under a single lock acquisition.
    fn get_setting_on(conn: &Connection, key: &str) -> Result<Option<String>> {
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        let mut rows = stmt.query(params![key])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }
    /// Writes a setting while the caller already holds the store connection.
    fn set_setting_on(conn: &Connection, key: &str, value: &str) -> Result<()> {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }
    pub fn approved_cleartext_origins(&self) -> Result<Vec<String>> {
        let conn = self.conn()?;
        let raw = Self::get_setting_on(&conn, "approved_cleartext_origins")?;
        let Some(raw) = raw else {
            return Ok(Vec::new());
        };
        let mut origins = serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default();
        origins.sort();
        origins.dedup();
        Ok(origins)
    }
    pub fn approve_cleartext_origin(&self, origin: &str) -> Result<()> {
        let origin = origin.trim().trim_end_matches('/');
        if origin.is_empty() {
            return Err(StorageError::Custom("HTTP origin cannot be empty".into()));
        }
        // The whole list is read and rewritten under one connection guard so
        // two concurrent approvals cannot drop each other's origin.
        let conn = self.conn()?;
        let mut origins = serde_json::from_str::<Vec<String>>(
            &Self::get_setting_on(&conn, "approved_cleartext_origins")?.unwrap_or_default(),
        )
        .unwrap_or_default();
        if !origins.iter().any(|existing| existing == origin) {
            origins.push(origin.to_string());
            origins.sort();
        }
        Self::set_setting_on(
            &conn,
            "approved_cleartext_origins",
            &serde_json::to_string(&origins)?,
        )
    }
    pub fn revoke_cleartext_origin(&self, origin: &str) -> Result<()> {
        let conn = self.conn()?;
        let mut origins = serde_json::from_str::<Vec<String>>(
            &Self::get_setting_on(&conn, "approved_cleartext_origins")?.unwrap_or_default(),
        )
        .unwrap_or_default();
        origins.retain(|existing| existing != origin);
        Self::set_setting_on(
            &conn,
            "approved_cleartext_origins",
            &serde_json::to_string(&origins)?,
        )
    }
    pub fn get_hidden_channels(&self) -> Result<Vec<String>> {
        if let Some(val) = self.get_setting("hidden_channel_ids")? {
            let ids: Vec<String> = serde_json::from_str(&val).unwrap_or_default();
            Ok(ids)
        } else {
            Ok(Vec::new())
        }
    }
    pub fn hide_channel(&self, channel_id: &str) -> Result<()> {
        // One connection guard across the read and the write, so a concurrent
        // hide/unhide cannot lose an update.
        let conn = self.conn()?;
        let mut ids = Self::hidden_channels_on(&conn)?;
        if !ids.iter().any(|i| i == channel_id) {
            ids.push(channel_id.to_string());
            let json = serde_json::to_string(&ids)?;
            Self::set_setting_on(&conn, "hidden_channel_ids", &json)?;
        }
        Ok(())
    }
    pub fn unhide_channel(&self, channel_id: &str) -> Result<()> {
        let conn = self.conn()?;
        let mut ids = Self::hidden_channels_on(&conn)?;
        ids.retain(|i| i != channel_id);
        let json = serde_json::to_string(&ids)?;
        Self::set_setting_on(&conn, "hidden_channel_ids", &json)
    }
    /// Reads the hidden-channel list while the caller holds the connection.
    fn hidden_channels_on(conn: &Connection) -> Result<Vec<String>> {
        Ok(serde_json::from_str(
            &Self::get_setting_on(conn, "hidden_channel_ids")?.unwrap_or_default(),
        )
        .unwrap_or_default())
    }
    pub fn clear_hidden_channels(&self) -> Result<()> {
        let empty: Vec<String> = Vec::new();
        let json = serde_json::to_string(&empty)?;
        self.set_setting("hidden_channel_ids", &json)?;
        Ok(())
    }
    pub fn get_selected_channel(&self) -> Result<Option<String>> {
        let val = self.get_setting("selected_single_channel")?;
        Ok(val.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all channels")))
    }
    pub fn set_selected_channel(&self, channel: Option<&str>) -> Result<()> {
        match channel {
            Some(c) if !c.trim().is_empty() && !c.eq_ignore_ascii_case("all channels") => {
                self.set_setting("selected_single_channel", c.trim())?;
            }
            _ => {
                self.remove_setting("selected_single_channel")?;
            }
        }
        Ok(())
    }
    pub fn get_excluded_tags(&self) -> Result<Vec<String>> {
        if let Some(val) = self.get_setting("excluded_tags")? {
            let tags: Vec<String> = serde_json::from_str(&val).unwrap_or_default();
            Ok(tags)
        } else {
            Ok(Vec::new())
        }
    }
    pub fn exclude_tag(&self, tag: &str) -> Result<()> {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        // One connection guard across the read and the write.
        let conn = self.conn()?;
        let mut tags = Self::excluded_tags_on(&conn)?;
        if !tags.iter().any(|t| t.eq_ignore_ascii_case(trimmed)) {
            tags.push(trimmed.to_string());
            let json = serde_json::to_string(&tags)?;
            Self::set_setting_on(&conn, "excluded_tags", &json)?;
        }
        Ok(())
    }
    pub fn remove_excluded_tag(&self, tag: &str) -> Result<()> {
        let conn = self.conn()?;
        let mut tags = Self::excluded_tags_on(&conn)?;
        tags.retain(|t| !t.eq_ignore_ascii_case(tag.trim()));
        let json = serde_json::to_string(&tags)?;
        Self::set_setting_on(&conn, "excluded_tags", &json)
    }
    /// Reads the excluded-tag list while the caller holds the connection.
    fn excluded_tags_on(conn: &Connection) -> Result<Vec<String>> {
        Ok(
            serde_json::from_str(&Self::get_setting_on(conn, "excluded_tags")?.unwrap_or_default())
                .unwrap_or_default(),
        )
    }
    pub fn get_home_categories(&self) -> Result<Option<Vec<String>>> {
        if let Some(val) = self.get_setting("selected_home_category_ids")? {
            let ids: Vec<String> = serde_json::from_str(&val).unwrap_or_default();
            Ok(Some(ids))
        } else {
            Ok(None)
        }
    }
    pub fn set_home_categories(&self, ids: Option<&[String]>) -> Result<()> {
        if let Some(ids) = ids {
            let json = serde_json::to_string(ids)?;
            self.set_setting("selected_home_category_ids", &json)?;
        } else {
            self.remove_setting("selected_home_category_ids")?;
        }
        Ok(())
    }
}
