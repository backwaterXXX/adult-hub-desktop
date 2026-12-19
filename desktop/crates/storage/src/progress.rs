//! Playback and Telegram progress, watch history and search history.

use crate::{LocalStore, Result};
use rusqlite::params;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TelegramProgressRecord {
    pub provider_video_id: String,
    pub channel_id: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub is_played: bool,
    pub updated_at: u64,
}

impl TelegramProgressRecord {
    pub fn progress_fraction(&self) -> f32 {
        if self.duration_ms > 0 {
            (self.position_ms as f32 / self.duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Telegram rows are keyed by the provider reference (`<channel>:<message>:<file>`).
/// Older builds stored the catalog id (`telegram:<ref>`) instead, and rows written
/// from a catalog item nested the prefix again (`telegram:telegram:<ref>`). Every
/// surface - resume shelf, details, player, phash - has to address the same material
/// with one key, otherwise the item is stored under one id and opened under another
/// and playback fails with a 404. Reads and writes therefore normalise to the bare
/// provider reference.
pub fn normalize_telegram_provider_id(id: &str) -> String {
    let mut value = id.trim();
    while let Some(rest) = value.strip_prefix("telegram:") {
        value = rest;
    }
    value.to_string()
}

/// Every stored spelling of the same Telegram key: the bare reference plus the
/// historical one- and two-prefix variants.
fn telegram_key_variants(bare: &str) -> [String; 3] {
    [
        bare.to_string(),
        format!("telegram:{bare}"),
        format!("telegram:telegram:{bare}"),
    ]
}

impl LocalStore {
    pub fn save_progress(
        &self,
        channel_id: &str,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
    ) -> Result<()> {
        self.save_progress_in_scope(
            &self.account_scope(),
            channel_id,
            video_id,
            position_ms,
            duration_ms,
        )
    }

    /// Writes progress for an explicit account scope. The background checkpoint
    /// worker uses this so a row written after an account switch still belongs
    /// to the account that was watching.
    pub fn save_progress_in_scope(
        &self,
        scope: &str,
        channel_id: &str,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
    ) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO local_progress (account_scope, channel_id, video_id, position_ms, duration_ms, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(account_scope, channel_id, video_id) DO UPDATE SET
                position_ms = ?4,
                duration_ms = ?5,
                updated_at = ?6",
            params![
                scope,
                channel_id,
                video_id,
                position_ms as i64,
                duration_ms as i64,
                now
            ],
        )?;
        Ok(())
    }
    pub fn get_progress(&self, channel_id: &str, video_id: &str) -> Result<Option<(u64, u64)>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT position_ms, duration_ms FROM local_progress
             WHERE account_scope = ?1 AND channel_id = ?2 AND video_id = ?3",
        )?;
        let mut rows = stmt.query(params![self.account_scope(), channel_id, video_id])?;
        if let Some(row) = rows.next()? {
            let pos: i64 = row.get(0)?;
            let dur: i64 = row.get(1)?;
            Ok(Some((pos.max(0) as u64, dur.max(0) as u64)))
        } else {
            Ok(None)
        }
    }
    pub fn save_telegram_progress(&self, record: &TelegramProgressRecord) -> Result<()> {
        self.save_telegram_progress_in_scope(&self.account_scope(), record)
    }

    /// Writes a Telegram progress row for an explicit account scope.
    pub fn save_telegram_progress_in_scope(
        &self,
        scope: &str,
        record: &TelegramProgressRecord,
    ) -> Result<()> {
        let channel = record.channel_id.as_deref().unwrap_or("telegram");
        let is_played = if record.is_played { 1 } else { 0 };
        let now = if record.updated_at > 0 {
            record.updated_at as i64
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64
        };

        let mut conn = self.conn()?;
        let bare = normalize_telegram_provider_id(&record.provider_video_id);
        let key = if bare.is_empty() {
            record.provider_video_id.trim().to_string()
        } else {
            bare
        };
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO local_progress (account_scope, channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(account_scope, channel_id, video_id) DO UPDATE SET
                position_ms = ?4,
                duration_ms = ?5,
                updated_at = ?6,
                is_played = ?7,
                title = CASE WHEN ?8 != '' THEN ?8 ELSE title END,
                thumbnail_url = COALESCE(?9, thumbnail_url)",
            params![
                scope,
                channel,
                key,
                record.position_ms as i64,
                record.duration_ms as i64,
                now,
                is_played,
                record.title,
                record.thumbnail_url,
            ],
        )?;
        // Rows written under a prefixed spelling describe the same material and
        // would otherwise produce a second, unusable resume card.
        let [_, prefixed, doubled] = telegram_key_variants(&key);
        tx.execute(
            "DELETE FROM local_progress
             WHERE account_scope = ?1 AND channel_id = ?2 AND video_id IN (?3, ?4)",
            params![scope, channel, prefixed, doubled],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn get_telegram_progress(
        &self,
        provider_video_id: &str,
    ) -> Result<Option<TelegramProgressRecord>> {
        self.get_telegram_progress_in_scope(&self.account_scope(), provider_video_id)
    }

    /// Reads a Telegram progress row of an explicit account scope.
    pub fn get_telegram_progress_in_scope(
        &self,
        scope: &str,
        provider_video_id: &str,
    ) -> Result<Option<TelegramProgressRecord>> {
        let conn = self.conn()?;
        let bare = normalize_telegram_provider_id(provider_video_id);
        let key = if bare.is_empty() {
            provider_video_id.trim().to_string()
        } else {
            bare
        };
        let [bare_key, prefixed, doubled] = telegram_key_variants(&key);
        let mut stmt = conn.prepare(
            "SELECT channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url
             FROM local_progress
             WHERE account_scope = ?1 AND video_id IN (?2, ?3, ?4)
             ORDER BY updated_at DESC LIMIT 1",
        )?;
        let mut rows = stmt.query(params![scope, bare_key, prefixed, doubled])?;
        if let Some(row) = rows.next()? {
            let channel_id: String = row.get(0)?;
            let video_id: String = row.get(1)?;
            let pos: i64 = row.get(2)?;
            let dur: i64 = row.get(3)?;
            let updated: i64 = row.get(4)?;
            let is_played: i32 = row.get(5)?;
            let title: String = row.get(6)?;
            let thumb: Option<String> = row.get(7)?;

            Ok(Some(TelegramProgressRecord {
                provider_video_id: normalize_telegram_provider_id(&video_id),
                channel_id: Some(channel_id),
                position_ms: pos.max(0) as u64,
                duration_ms: dur.max(0) as u64,
                title,
                thumbnail_url: thumb,
                is_played: is_played != 0,
                updated_at: updated.max(0) as u64,
            }))
        } else {
            Ok(None)
        }
    }
    pub fn mark_telegram_played(
        &self,
        provider_video_id: &str,
        is_played: bool,
        title: Option<&str>,
        thumbnail_url: Option<&str>,
        channel_id: Option<&str>,
    ) -> Result<()> {
        self.mark_telegram_played_in_scope(
            &self.account_scope(),
            provider_video_id,
            is_played,
            title,
            thumbnail_url,
            channel_id,
        )
    }

    /// Marks a Telegram item played or unwatched inside an explicit account
    /// scope.
    pub fn mark_telegram_played_in_scope(
        &self,
        scope: &str,
        provider_video_id: &str,
        is_played: bool,
        title: Option<&str>,
        thumbnail_url: Option<&str>,
        channel_id: Option<&str>,
    ) -> Result<()> {
        let existing = self.get_telegram_progress_in_scope(scope, provider_video_id)?;
        let channel = channel_id
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|e| e.channel_id.clone()))
            .unwrap_or_else(|| "telegram".into());
        let pos = if is_played {
            0
        } else {
            existing.as_ref().map(|e| e.position_ms).unwrap_or(0)
        };
        let dur = existing.as_ref().map(|e| e.duration_ms).unwrap_or(0);
        let title_str = title
            .map(str::to_string)
            .or_else(|| existing.as_ref().map(|e| e.title.clone()))
            .unwrap_or_else(|| "Telegram Video".into());
        let thumb_str = thumbnail_url
            .map(str::to_string)
            .or_else(|| existing.as_ref().and_then(|e| e.thumbnail_url.clone()));

        let record = TelegramProgressRecord {
            provider_video_id: provider_video_id.into(),
            channel_id: Some(channel),
            position_ms: pos,
            duration_ms: dur,
            title: title_str,
            thumbnail_url: thumb_str,
            is_played,
            updated_at: 0,
        };
        self.save_telegram_progress_in_scope(scope, &record)
    }
    /// Move local playback state and watch-history rows from a stale item id
    /// (for example a legacy Telegram hash) to the canonical catalog id.
    pub fn migrate_item_identity(&self, old_id: &str, new_id: &str) -> Result<()> {
        if old_id.trim().is_empty() || new_id.trim().is_empty() || old_id == new_id {
            return Ok(());
        }
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;

        let scope = self.account_scope();
        let progress_rows = {
            let mut stmt = tx.prepare(
                "SELECT channel_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url
                 FROM local_progress WHERE account_scope = ?1 AND video_id = ?2",
            )?;
            let rows = stmt.query_map(params![scope, old_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (channel_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail) in
            progress_rows
        {
            tx.execute(
                "INSERT INTO local_progress
                    (account_scope, channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(account_scope, channel_id, video_id) DO UPDATE SET
                    position_ms = excluded.position_ms,
                    duration_ms = excluded.duration_ms,
                    updated_at = MAX(updated_at, excluded.updated_at),
                    is_played = excluded.is_played,
                    title = CASE WHEN excluded.title != '' THEN excluded.title ELSE local_progress.title END,
                    thumbnail_url = COALESCE(excluded.thumbnail_url, local_progress.thumbnail_url)",
                params![
                    scope,
                    channel_id,
                    new_id,
                    position_ms,
                    duration_ms,
                    updated_at,
                    is_played,
                    title,
                    thumbnail
                ],
            )?;
        }
        tx.execute(
            "DELETE FROM local_progress WHERE account_scope = ?1 AND video_id = ?2",
            params![scope, old_id],
        )?;

        let history_json = match tx.query_row(
            "SELECT item_json FROM watch_history WHERE account_scope = ?1 AND item_id = ?2",
            params![scope, old_id],
            |row| row.get::<_, String>(0),
        ) {
            Ok(json) => Some(json),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(json) = history_json {
            let rewritten = match serde_json::from_str::<serde_json::Value>(&json) {
                Ok(mut value) => {
                    if let Some(object) = value.as_object_mut() {
                        object.insert(
                            "id".to_string(),
                            serde_json::Value::String(new_id.to_string()),
                        );
                    }
                    serde_json::to_string(&value).unwrap_or(json)
                }
                Err(_) => json,
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            tx.execute(
                "INSERT INTO watch_history (account_scope, item_id, watched_at, item_json)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(account_scope, item_id) DO UPDATE SET watched_at = ?3, item_json = ?4",
                params![scope, new_id, now, rewritten],
            )?;
            tx.execute(
                "DELETE FROM watch_history WHERE account_scope = ?1 AND item_id = ?2",
                params![scope, old_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn get_all_telegram_progress(&self, limit: usize) -> Result<Vec<TelegramProgressRecord>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url
             FROM local_progress
             WHERE account_scope = ?1
             ORDER BY updated_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![self.account_scope(), limit as i64], |row| {
            let channel_id: String = row.get(0)?;
            let video_id: String = row.get(1)?;
            let pos: i64 = row.get(2)?;
            let dur: i64 = row.get(3)?;
            let updated: i64 = row.get(4)?;
            let is_played: i32 = row.get(5)?;
            let title: String = row.get(6)?;
            let thumb: Option<String> = row.get(7)?;

            Ok(TelegramProgressRecord {
                provider_video_id: normalize_telegram_provider_id(&video_id),
                channel_id: Some(channel_id),
                position_ms: pos.max(0) as u64,
                duration_ms: dur.max(0) as u64,
                title,
                thumbnail_url: thumb,
                is_played: is_played != 0,
                updated_at: updated.max(0) as u64,
            })
        })?;

        let mut results = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for r in rows {
            let record = r?;
            // The same material can still be stored under several spellings
            // (for example a `local` row keyed by the catalog id next to a
            // Telegram row keyed by the provider reference). Rows arrive newest
            // first, so the first spelling wins and the shelf shows one card.
            if seen.insert(record.provider_video_id.clone()) {
                results.push(record);
            }
        }
        Ok(results)
    }
    /// Drop all local state for an item that the catalog no longer knows
    /// about, including the historical Telegram prefix spellings.
    pub fn forget_item(&self, item_id: &str) -> Result<()> {
        let trimmed = item_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let mut ids = vec![trimmed.to_string()];
        if trimmed.starts_with("telegram:") || trimmed.contains(':') {
            let bare = normalize_telegram_provider_id(trimmed);
            if !bare.is_empty() {
                ids.push(bare.clone());
                ids.push(format!("telegram:{bare}"));
                ids.push(format!("telegram:telegram:{bare}"));
            }
        }
        ids.sort();
        ids.dedup();
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        let scope = self.account_scope();
        for id in ids {
            tx.execute(
                "DELETE FROM local_progress WHERE account_scope = ?1 AND video_id = ?2",
                params![scope, id],
            )?;
            tx.execute(
                "DELETE FROM watch_history WHERE account_scope = ?1 AND item_id = ?2",
                params![scope, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn clear_telegram_progress(&self, provider_video_id: &str) -> Result<()> {
        let conn = self.conn()?;
        let bare = normalize_telegram_provider_id(provider_video_id);
        let key = if bare.is_empty() {
            provider_video_id.trim().to_string()
        } else {
            bare
        };
        let [bare_key, prefixed, doubled] = telegram_key_variants(&key);
        conn.execute(
            "DELETE FROM local_progress
             WHERE account_scope = ?1 AND video_id IN (?2, ?3, ?4)",
            params![self.account_scope(), bare_key, prefixed, doubled],
        )?;
        Ok(())
    }
    /// Clears the local progress of the signed-in account only: the rows of
    /// another account are not this user's to delete.
    pub fn clear_all_progress(&self) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "DELETE FROM local_progress WHERE account_scope = ?1",
            params![self.account_scope()],
        )?;
        Ok(())
    }
    pub fn clear_played_history(&self) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "DELETE FROM watch_history WHERE account_scope = ?1",
            params![self.account_scope()],
        )?;
        conn.execute(
            "DELETE FROM local_progress WHERE account_scope = ?1 AND is_played = 1",
            params![self.account_scope()],
        )?;
        Ok(())
    }
    pub fn record_watch_history(&self, item_id: &str, item_json: &str) -> Result<()> {
        self.record_watch_history_in_scope(&self.account_scope(), item_id, item_json)
    }

    /// Records watch history for an explicit account scope, so a row written
    /// after an account switch still belongs to the account that watched.
    pub fn record_watch_history_in_scope(
        &self,
        scope: &str,
        item_id: &str,
        item_json: &str,
    ) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO watch_history (account_scope, item_id, watched_at, item_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(account_scope, item_id) DO UPDATE SET watched_at = ?3, item_json = ?4",
            params![scope, item_id, now, item_json],
        )?;
        // The history cap applies per account.
        tx.execute(
            "DELETE FROM watch_history WHERE account_scope = ?1 AND item_id IN (
                SELECT item_id FROM watch_history
                WHERE account_scope = ?1 ORDER BY watched_at DESC LIMIT -1 OFFSET 100
            )",
            params![scope],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn get_watch_history(&self, limit: usize) -> Result<Vec<String>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT item_json FROM watch_history
             WHERE account_scope = ?1 ORDER BY watched_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![self.account_scope(), limit as i64], |row| {
            row.get(0)
        })?;
        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }
        Ok(items)
    }
    pub fn add_search_query(&self, query: &str) -> Result<()> {
        self.add_search_query_context("movies", query)
    }
    pub fn add_search_query_context(&self, context: &str, query: &str) -> Result<()> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let context = if context.trim().is_empty() {
            "movies"
        } else {
            context.trim()
        };

        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO search_history (context, query, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(context, query) DO UPDATE SET created_at = ?3",
            params![context, trimmed, now],
        )?;
        Ok(())
    }
    pub fn get_search_history(&self, limit: usize) -> Result<Vec<String>> {
        self.get_search_history_context("movies", limit)
    }
    pub fn get_search_history_context(&self, context: &str, limit: usize) -> Result<Vec<String>> {
        let context = if context.trim().is_empty() {
            "movies"
        } else {
            context.trim()
        };
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT query FROM search_history WHERE context = ?1 ORDER BY created_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![context, limit as i64], |row| row.get(0))?;
        let mut results = Vec::new();
        for r in rows {
            results.push(r?);
        }
        Ok(results)
    }
    pub fn clear_search_history(&self) -> Result<()> {
        let conn = self.conn()?;
        conn.execute("DELETE FROM search_history", [])?;
        Ok(())
    }
    pub fn clear_search_history_context(&self, context: &str) -> Result<()> {
        let context = if context.trim().is_empty() {
            "movies"
        } else {
            context.trim()
        };
        let conn = self.conn()?;
        conn.execute(
            "DELETE FROM search_history WHERE context = ?1",
            params![context],
        )?;
        Ok(())
    }
}
