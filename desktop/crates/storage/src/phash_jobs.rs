//! Persisted pHash jobs, one per resolver scope and video.

use crate::{LocalStore, Result};
use rusqlite::params;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredPhashJob {
    pub resolver_scope: String,
    pub video_id: String,
    pub job_id: Option<String>,
    pub state: String,
    pub error_code: Option<String>,
    pub duration_us: Option<u64>,
    pub updated_at: u64,
    /// Status polls already spent on this job. Persisted so a restart cannot
    /// reset the observation budget and poll a task forever.
    pub poll_count: usize,
    /// Unix milliseconds when this client started observing the job; `0` means
    /// "not started yet" and is stamped on the first poll.
    pub observing_since_ms: u64,
}

impl LocalStore {
    pub fn save_phash_job(&self, job: &StoredPhashJob) -> Result<()> {
        let now = if job.updated_at > 0 {
            job.updated_at as i64
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64
        };

        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO phash_jobs (resolver_scope, video_id, job_id, state, error_code, duration_us, updated_at, poll_count, observing_since_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(resolver_scope, video_id) DO UPDATE SET
                job_id = ?3,
                state = ?4,
                error_code = ?5,
                duration_us = ?6,
                updated_at = ?7,
                poll_count = ?8,
                observing_since_ms = ?9",
            params![
                job.resolver_scope,
                job.video_id,
                job.job_id,
                job.state,
                job.error_code,
                job.duration_us.map(|d| d as i64),
                now,
                job.poll_count as i64,
                job.observing_since_ms as i64,
            ],
        )?;

        // Trim to MAX_JOBS (200), matching Android PhashJobStore
        tx.execute(
            "DELETE FROM phash_jobs WHERE (resolver_scope, video_id) NOT IN (
                SELECT resolver_scope, video_id FROM phash_jobs ORDER BY updated_at DESC LIMIT 200
            )",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn get_phash_job(
        &self,
        resolver_scope: &str,
        video_id: &str,
    ) -> Result<Option<StoredPhashJob>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT resolver_scope, video_id, job_id, state, error_code, duration_us, updated_at, poll_count, observing_since_ms
             FROM phash_jobs WHERE resolver_scope = ?1 AND video_id = ?2",
        )?;
        let mut rows = stmt.query(params![resolver_scope, video_id])?;
        if let Some(row) = rows.next()? {
            let resolver_scope: String = row.get(0)?;
            let video_id: String = row.get(1)?;
            let job_id: Option<String> = row.get(2)?;
            let state: String = row.get(3)?;
            let error_code: Option<String> = row.get(4)?;
            let dur: Option<i64> = row.get(5)?;
            let updated: i64 = row.get(6)?;
            let polls: i64 = row.get(7)?;
            let observing_since_ms: i64 = row.get(8)?;
            Ok(Some(StoredPhashJob {
                resolver_scope,
                video_id,
                job_id,
                state,
                error_code,
                duration_us: dur.map(|d| d.max(0) as u64),
                updated_at: updated.max(0) as u64,
                poll_count: polls.max(0) as usize,
                observing_since_ms: observing_since_ms.max(0) as u64,
            }))
        } else {
            Ok(None)
        }
    }
    pub fn get_phash_jobs_for_scope(&self, resolver_scope: &str) -> Result<Vec<StoredPhashJob>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT resolver_scope, video_id, job_id, state, error_code, duration_us, updated_at, poll_count, observing_since_ms
             FROM phash_jobs WHERE resolver_scope = ?1 ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map(params![resolver_scope], |row| {
            let resolver_scope: String = row.get(0)?;
            let video_id: String = row.get(1)?;
            let job_id: Option<String> = row.get(2)?;
            let state: String = row.get(3)?;
            let error_code: Option<String> = row.get(4)?;
            let dur: Option<i64> = row.get(5)?;
            let updated: i64 = row.get(6)?;
            let polls: i64 = row.get(7)?;
            let observing_since_ms: i64 = row.get(8)?;
            Ok(StoredPhashJob {
                resolver_scope,
                video_id,
                job_id,
                state,
                error_code,
                duration_us: dur.map(|d| d.max(0) as u64),
                updated_at: updated.max(0) as u64,
                poll_count: polls.max(0) as usize,
                observing_since_ms: observing_since_ms.max(0) as u64,
            })
        })?;
        let mut results = Vec::new();
        for r in rows {
            results.push(r?);
        }
        Ok(results)
    }
    pub fn remove_phash_job(&self, resolver_scope: &str, video_id: &str) -> Result<()> {
        let conn = self.conn()?;
        conn.execute(
            "DELETE FROM phash_jobs WHERE resolver_scope = ?1 AND video_id = ?2",
            params![resolver_scope, video_id],
        )?;
        Ok(())
    }
    pub fn clear_all_phash_jobs(&self) -> Result<()> {
        let conn = self.conn()?;
        conn.execute("DELETE FROM phash_jobs", [])?;
        Ok(())
    }
}
