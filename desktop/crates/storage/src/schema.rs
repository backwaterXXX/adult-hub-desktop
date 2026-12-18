//! The SQLite handle, its schema and the migrations that build it.

use crate::session::{create_private_dir, ensure_private_file};
use crate::{Result, StorageError};
use rusqlite::Connection;
use std::path::Path;
use std::sync::Mutex;

pub struct LocalStore {
    conn: Mutex<Connection>,
    /// Account (server + user) the local playback state belongs to. Rows are
    /// stored with this scope, so nothing written by one account can be read by
    /// the next one.
    account_scope: Mutex<String>,
}

/// Stable scope key for one account: the normalised server address and the
/// account name, nothing more. It is a local database key, never a credential,
/// so no token reaches this value.
pub fn account_scope_key(server_url: &str, username: &str) -> String {
    let normalized_server = server_url.trim().trim_end_matches('/').to_ascii_lowercase();
    format!("{normalized_server}|{}", username.trim())
}

/// Tune the SQLite connection for a desktop app that reads on the UI thread
/// while background workers write progress and history.
///
/// Defaults are `journal_mode=DELETE` with `synchronous=FULL`: every commit
/// fsyncs and takes a write lock that blocks readers. WAL + NORMAL keeps reads
/// non-blocking, and the busy timeout turns an unlucky overlap into a short wait
/// instead of an immediate `SQLITE_BUSY`.
fn tune_connection(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_millis(5_000))?;
    conn.execute_batch(
        "PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-8192;",
    )?;
    let wal_enabled = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))
        .is_ok_and(|mode| mode.eq_ignore_ascii_case("wal"));
    if wal_enabled {
        conn.execute_batch("PRAGMA synchronous=NORMAL;")?;
    }
    Ok(())
}

pub fn default_db_path() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return std::path::PathBuf::from(appdata)
                .join("AdultHubDesktop")
                .join("store.db");
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            return std::path::PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("adult-hub-desktop")
                .join("store.db");
        }
    }
    std::path::PathBuf::from("adult_hub.db")
}

impl LocalStore {
    pub(crate) fn conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| StorageError::Custom("database mutex poisoned".into()))
    }
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        // Create the database file owner-only before SQLite opens it. SQLite
        // gives its journal and WAL files the database file's permissions.
        ensure_private_file(path)?;
        let conn = Connection::open(path)?;
        tune_connection(&conn)?;
        let store = Self {
            conn: Mutex::new(conn),
            account_scope: Mutex::new(String::new()),
        };
        store.run_migrations()?;
        Ok(store)
    }
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        tune_connection(&conn)?;
        let store = Self {
            conn: Mutex::new(conn),
            account_scope: Mutex::new(String::new()),
        };
        store.run_migrations()?;
        Ok(store)
    }

    /// Points local playback state at an account. An empty scope means "nobody
    /// is signed in": rows written before the first sign-in and rows of another
    /// account stay invisible.
    pub fn set_account_scope(&self, scope: &str) {
        if let Ok(mut current) = self.account_scope.lock() {
            *current = scope.trim().to_string();
        }
    }

    pub fn account_scope(&self) -> String {
        self.account_scope
            .lock()
            .map(|scope| scope.clone())
            .unwrap_or_default()
    }
    fn run_migrations(&self) -> Result<()> {
        let mut conn = self.conn()?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS schema_version (
                version INTEGER PRIMARY KEY
            );
            ",
        )?;

        let current_version: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_version",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if current_version < 1 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS settings (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS search_history (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    query TEXT UNIQUE NOT NULL,
                    created_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS local_progress (
                    channel_id TEXT NOT NULL,
                    video_id TEXT NOT NULL,
                    position_ms INTEGER NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    is_played INTEGER NOT NULL DEFAULT 0,
                    title TEXT NOT NULL DEFAULT '',
                    thumbnail_url TEXT,
                    PRIMARY KEY (channel_id, video_id)
                );

                INSERT INTO schema_version (version) VALUES (1);
                ",
            )?;
            tx.commit()?;
        }

        let v2_needed = current_version < 2
            && conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('local_progress') WHERE name = 'is_played'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| count == 0)
                .unwrap_or(false);

        if v2_needed {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                ALTER TABLE local_progress ADD COLUMN is_played INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE local_progress ADD COLUMN title TEXT NOT NULL DEFAULT '';
                ALTER TABLE local_progress ADD COLUMN thumbnail_url TEXT;
                INSERT INTO schema_version (version) VALUES (2);
                ",
            )?;
            tx.commit()?;
        }

        let v3_needed = current_version < 3
            && conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='phash_jobs'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| count == 0)
                .unwrap_or(false);

        if v3_needed {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS phash_jobs (
                    video_id TEXT PRIMARY KEY,
                    job_id TEXT,
                    state TEXT NOT NULL,
                    error_code TEXT,
                    duration_us INTEGER,
                    updated_at INTEGER NOT NULL
                );
                INSERT INTO schema_version (version) VALUES (3);
                ",
            )?;
            tx.commit()?;
        }

        if current_version < 4 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS watch_history (
                    item_id TEXT PRIMARY KEY,
                    watched_at INTEGER NOT NULL,
                    item_json TEXT NOT NULL
                );
                INSERT INTO schema_version (version) VALUES (4);
                ",
            )?;
            tx.commit()?;
        }

        if current_version < 5 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                ALTER TABLE phash_jobs RENAME TO phash_jobs_v4;
                CREATE TABLE phash_jobs (
                    resolver_scope TEXT NOT NULL,
                    video_id TEXT NOT NULL,
                    job_id TEXT,
                    state TEXT NOT NULL,
                    error_code TEXT,
                    duration_us INTEGER,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (resolver_scope, video_id)
                );
                INSERT INTO phash_jobs (resolver_scope, video_id, job_id, state, error_code, duration_us, updated_at)
                    SELECT '', video_id, job_id, state, error_code, duration_us, updated_at FROM phash_jobs_v4;
                DROP TABLE phash_jobs_v4;
                INSERT INTO schema_version (version) VALUES (5);
                ",
            )?;
            tx.commit()?;
        }

        if current_version < 6 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                ALTER TABLE search_history RENAME TO search_history_v5;
                CREATE TABLE search_history (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    context TEXT NOT NULL DEFAULT 'movies',
                    query TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    UNIQUE(context, query)
                );
                INSERT INTO search_history (context, query, created_at)
                    SELECT 'movies', query, created_at FROM search_history_v5;
                DROP TABLE search_history_v5;
                CREATE INDEX IF NOT EXISTS idx_search_history_ctx_date
                    ON search_history (context, created_at DESC);
                INSERT INTO schema_version (version) VALUES (6);
                ",
            )?;
            tx.commit()?;
        }

        if current_version < 7 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_local_progress_updated_at
                    ON local_progress (updated_at DESC);
                CREATE INDEX IF NOT EXISTS idx_watch_history_watched_at
                    ON watch_history (watched_at DESC);
                INSERT INTO schema_version (version) VALUES (7);
                ",
            )?;
            tx.commit()?;
        }

        if current_version < 8 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                CREATE INDEX IF NOT EXISTS idx_local_progress_video_id
                    ON local_progress (video_id);
                INSERT INTO schema_version (version) VALUES (8);
                ",
            )?;
            tx.commit()?;
        }

        // The observation budget of a stored pHash job has to survive an app
        // restart, otherwise a restart resets the poll count and one job can be
        // polled forever.
        if current_version < 9 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                ALTER TABLE phash_jobs ADD COLUMN poll_count INTEGER NOT NULL DEFAULT 0;
                ALTER TABLE phash_jobs ADD COLUMN observing_since_ms INTEGER NOT NULL DEFAULT 0;
                INSERT INTO schema_version (version) VALUES (9);
                ",
            )?;
            tx.commit()?;
        }

        // Per-account isolation of local playback state and watch history.
        // Rows written before this migration keep the empty scope, which no
        // signed-in account reads, so an old installation's anonymous history
        // can never be attributed to the next user.
        if current_version < 10 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "
                ALTER TABLE local_progress RENAME TO local_progress_v9;
                CREATE TABLE local_progress (
                    account_scope TEXT NOT NULL DEFAULT '',
                    channel_id TEXT NOT NULL,
                    video_id TEXT NOT NULL,
                    position_ms INTEGER NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    is_played INTEGER NOT NULL DEFAULT 0,
                    title TEXT NOT NULL DEFAULT '',
                    thumbnail_url TEXT,
                    PRIMARY KEY (account_scope, channel_id, video_id)
                );
                INSERT INTO local_progress
                    (account_scope, channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url)
                    SELECT '', channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url
                    FROM local_progress_v9;
                DROP TABLE local_progress_v9;

                ALTER TABLE watch_history RENAME TO watch_history_v9;
                CREATE TABLE watch_history (
                    account_scope TEXT NOT NULL DEFAULT '',
                    item_id TEXT NOT NULL,
                    watched_at INTEGER NOT NULL,
                    item_json TEXT NOT NULL,
                    PRIMARY KEY (account_scope, item_id)
                );
                INSERT INTO watch_history (account_scope, item_id, watched_at, item_json)
                    SELECT '', item_id, watched_at, item_json FROM watch_history_v9;
                DROP TABLE watch_history_v9;

                CREATE INDEX IF NOT EXISTS idx_local_progress_updated_at
                    ON local_progress (updated_at DESC);
                CREATE INDEX IF NOT EXISTS idx_local_progress_video_id
                    ON local_progress (video_id);
                CREATE INDEX IF NOT EXISTS idx_local_progress_scope
                    ON local_progress (account_scope, updated_at DESC);
                CREATE INDEX IF NOT EXISTS idx_watch_history_watched_at
                    ON watch_history (watched_at DESC);
                CREATE INDEX IF NOT EXISTS idx_watch_history_scope
                    ON watch_history (account_scope, watched_at DESC);
                INSERT INTO schema_version (version) VALUES (10);
                ",
            )?;
            tx.commit()?;
        }

        Ok(())
    }
    pub fn execute_raw_for_test(&self, sql: &str) -> Result<()> {
        let conn = self.conn()?;
        conn.execute_batch(sql)?;
        Ok(())
    }
}
