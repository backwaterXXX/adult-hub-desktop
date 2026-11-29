//! Key/value settings, HTTP consent, hidden channels and tag filters.

use crate::{LocalStore, Result, StorageError};
use rusqlite::params;

impl LocalStore {
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        let mut rows = stmt.query(params![key])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }
    pub fn remove_setting(&self, key: &str) -> Result<()> {
        let conn = self.conn()?;
        conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        Ok(())
    }
    pub fn approved_cleartext_origins(&self) -> Result<Vec<String>> {
        let Some(raw) = self.get_setting("approved_cleartext_origins")? else {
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
        let mut origins = self.approved_cleartext_origins()?;
        if !origins.iter().any(|existing| existing == origin) {
            origins.push(origin.to_string());
            origins.sort();
        }
        self.set_setting(
            "approved_cleartext_origins",
            &serde_json::to_string(&origins)?,
        )
    }
    pub fn revoke_cleartext_origin(&self, origin: &str) -> Result<()> {
        let mut origins = self.approved_cleartext_origins()?;
        origins.retain(|existing| existing != origin);
        self.set_setting(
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
        let mut ids = self.get_hidden_channels()?;
        if !ids.iter().any(|i| i == channel_id) {
            ids.push(channel_id.to_string());
            let json = serde_json::to_string(&ids)?;
            self.set_setting("hidden_channel_ids", &json)?;
        }
        Ok(())
    }
    pub fn unhide_channel(&self, channel_id: &str) -> Result<()> {
        let mut ids = self.get_hidden_channels()?;
        ids.retain(|i| i != channel_id);
        let json = serde_json::to_string(&ids)?;
        self.set_setting("hidden_channel_ids", &json)?;
        Ok(())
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
        let mut tags = self.get_excluded_tags()?;
        if !tags.iter().any(|t| t.eq_ignore_ascii_case(trimmed)) {
            tags.push(trimmed.to_string());
            let json = serde_json::to_string(&tags)?;
            self.set_setting("excluded_tags", &json)?;
        }
        Ok(())
    }
    pub fn remove_excluded_tag(&self, tag: &str) -> Result<()> {
        let mut tags = self.get_excluded_tags()?;
        tags.retain(|t| !t.eq_ignore_ascii_case(tag.trim()));
        let json = serde_json::to_string(&tags)?;
        self.set_setting("excluded_tags", &json)?;
        Ok(())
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
