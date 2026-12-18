//! Per-account isolation of local progress and watch history.
//!
//! Nothing written for one account may be read by the next one, and rows from
//! an installation that was never signed in must not be attributed to the first
//! account that signs in.

use crate::{LocalStore, TelegramProgressRecord, account_scope_key};

const SERVER_A: &str = "http://hub-a.local";
const SERVER_B: &str = "http://hub-b.local";

fn telegram_record(video: &str, position_ms: u64) -> TelegramProgressRecord {
    TelegramProgressRecord {
        provider_video_id: video.into(),
        channel_id: Some("telegram".into()),
        position_ms,
        duration_ms: 600_000,
        title: "A film".into(),
        thumbnail_url: None,
        is_played: false,
        updated_at: 0,
    }
}

#[test]
fn progress_written_by_one_account_is_invisible_to_the_next() {
    let store = LocalStore::open_in_memory().unwrap();
    let account_a = account_scope_key(SERVER_A, "alice");
    let account_b = account_scope_key(SERVER_B, "bob");

    store.set_account_scope(&account_a);
    store
        .save_progress("local", "video-1", 300_000, 600_000)
        .unwrap();
    store
        .save_telegram_progress(&telegram_record("telegram:-1:2:3", 300_000))
        .unwrap();
    assert!(store.get_progress("local", "video-1").unwrap().is_some());

    store.set_account_scope(&account_b);
    assert_eq!(
        store.get_progress("local", "video-1").unwrap(),
        None,
        "another account must not see this position"
    );
    assert!(
        store
            .get_telegram_progress("telegram:-1:2:3")
            .unwrap()
            .is_none()
    );
    assert!(store.get_all_telegram_progress(10).unwrap().is_empty());

    store.set_account_scope(&account_a);
    assert_eq!(
        store.get_progress("local", "video-1").unwrap(),
        Some((300_000, 600_000))
    );
}

#[test]
fn anonymous_rows_never_become_the_first_accounts_position() {
    let store = LocalStore::open_in_memory().unwrap();
    // The state an earlier build (or a signed-out session) left behind.
    store.set_account_scope("");
    store
        .save_progress("local", "video-2", 420_000, 600_000)
        .unwrap();
    store
        .record_watch_history("video-2", r#"{"id":"video-2"}"#)
        .unwrap();

    store.set_account_scope(&account_scope_key(SERVER_A, "alice"));
    assert_eq!(
        store.get_progress("local", "video-2").unwrap(),
        None,
        "an old anonymous position must not resume for a new user"
    );
    assert!(store.get_watch_history(10).unwrap().is_empty());
}

#[test]
fn watch_history_is_per_account() {
    let store = LocalStore::open_in_memory().unwrap();
    let account_a = account_scope_key(SERVER_A, "alice");
    let account_b = account_scope_key(SERVER_B, "bob");

    store.set_account_scope(&account_a);
    store
        .record_watch_history("video-3", r#"{"id":"video-3","title":"Alice"}"#)
        .unwrap();

    store.set_account_scope(&account_b);
    assert!(store.get_watch_history(10).unwrap().is_empty());
    store
        .record_watch_history("video-9", r#"{"id":"video-9","title":"Bob"}"#)
        .unwrap();
    assert_eq!(store.get_watch_history(10).unwrap().len(), 1);

    store.set_account_scope(&account_a);
    let history = store.get_watch_history(10).unwrap();
    assert_eq!(history.len(), 1);
    assert!(history[0].contains("Alice"));
}

#[test]
fn the_played_flag_is_scoped_to_the_account_that_watched() {
    let store = LocalStore::open_in_memory().unwrap();
    let account_a = account_scope_key(SERVER_A, "alice");

    store.set_account_scope(&account_a);
    store
        .save_telegram_progress(&telegram_record("telegram:-1:2:3", 599_000))
        .unwrap();
    store
        .mark_telegram_played("telegram:-1:2:3", true, Some("A film"), None, None)
        .unwrap();
    assert!(
        store
            .get_telegram_progress("telegram:-1:2:3")
            .unwrap()
            .unwrap()
            .is_played
    );

    store.set_account_scope(&account_scope_key(SERVER_A, "carol"));
    assert!(
        store
            .get_telegram_progress("telegram:-1:2:3")
            .unwrap()
            .is_none(),
        "a second user on the same server does not inherit the played flag"
    );
}

#[test]
fn a_queued_checkpoint_keeps_the_scope_it_was_reached_in() {
    let store = LocalStore::open_in_memory().unwrap();
    let account_a = account_scope_key(SERVER_A, "alice");
    let account_b = account_scope_key(SERVER_B, "bob");

    // The checkpoint worker may run after the user already switched account; the
    // write still belongs to the session that produced it.
    store.set_account_scope(&account_b);
    store
        .save_progress_in_scope(&account_a, "local", "video-4", 90_000, 600_000)
        .unwrap();

    assert_eq!(
        store.get_progress("local", "video-4").unwrap(),
        None,
        "the new account does not see the previous account's write"
    );
    store.set_account_scope(&account_a);
    assert_eq!(
        store.get_progress("local", "video-4").unwrap(),
        Some((90_000, 600_000))
    );
}

#[test]
fn clearing_progress_touches_only_the_signed_in_account() {
    let store = LocalStore::open_in_memory().unwrap();
    let account_a = account_scope_key(SERVER_A, "alice");
    let account_b = account_scope_key(SERVER_B, "bob");

    store.set_account_scope(&account_a);
    store
        .save_progress("local", "video-5", 10_000, 600_000)
        .unwrap();
    store.set_account_scope(&account_b);
    store
        .save_progress("local", "video-5", 20_000, 600_000)
        .unwrap();

    store.clear_all_progress().unwrap();
    assert_eq!(store.get_progress("local", "video-5").unwrap(), None);

    store.set_account_scope(&account_a);
    assert_eq!(
        store.get_progress("local", "video-5").unwrap(),
        Some((10_000, 600_000)),
        "another account's rows are not the current user's to delete"
    );
}

#[test]
fn the_scope_key_is_stable_and_server_aware() {
    assert_eq!(
        account_scope_key(SERVER_A, "alice"),
        account_scope_key("http://HUB-A.local/", " alice ")
    );
    assert_ne!(
        account_scope_key(SERVER_A, "alice"),
        account_scope_key(SERVER_B, "alice")
    );
    assert_ne!(
        account_scope_key(SERVER_A, "alice"),
        account_scope_key(SERVER_A, "bob")
    );
    // The key never carries a credential.
    let key = account_scope_key(SERVER_A, "alice");
    assert!(!key.contains("token"));
    assert!(key.starts_with("http://hub-a.local|"));
}

#[test]
fn a_row_written_before_the_upgrade_stays_invisible_after_it() {
    // Exactly what schema v10 does to an existing database: the old rows keep the
    // empty scope. Reproduced with the same raw insert a v9 build performed.
    let store = LocalStore::open_in_memory().unwrap();
    store
        .execute_raw_for_test(
            "INSERT INTO local_progress
                (channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url)
             VALUES ('local', 'video-pre-v10', 420000, 600000, 1000, 0, 'Old row', NULL)",
        )
        .unwrap();
    store
        .execute_raw_for_test(
            "INSERT INTO watch_history (item_id, watched_at, item_json)
             VALUES ('video-pre-v10', 1000, '{\"id\":\"video-pre-v10\"}')",
        )
        .unwrap();

    // Signed out (empty scope) still sees the legacy rows: the very first build
    // without an account has to keep working.
    assert!(
        store
            .get_progress("local", "video-pre-v10")
            .unwrap()
            .is_some()
    );
    assert_eq!(store.get_watch_history(10).unwrap().len(), 1);

    // The first account that signs in must not inherit them.
    store.set_account_scope(&account_scope_key(SERVER_A, "alice"));
    assert_eq!(
        store.get_progress("local", "video-pre-v10").unwrap(),
        None,
        "a pre-v10 row is not this account's position"
    );
    assert!(store.get_watch_history(10).unwrap().is_empty());
    assert!(store.get_all_telegram_progress(10).unwrap().is_empty());
}

/// The `v9` schema as that build left it: no `account_scope` column anywhere.
const V9_SCHEMA: &str = "
    CREATE TABLE schema_version (version INTEGER PRIMARY KEY);
    INSERT INTO schema_version (version) VALUES (9);

    CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE search_history (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        query TEXT UNIQUE NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE local_progress (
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
    CREATE TABLE watch_history (
        item_id TEXT PRIMARY KEY,
        watched_at INTEGER NOT NULL,
        item_json TEXT NOT NULL
    );
";

#[test]
fn the_upgrade_moves_v9_rows_into_the_anonymous_scope() {
    // A real migration, not a shape: build the v9 database on disk, open it with
    // the current build and read what it kept.
    let dir = std::env::temp_dir().join(format!("ah-storage-v9-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("local.db");

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(V9_SCHEMA).unwrap();
        conn.execute_batch(
            "
            INSERT INTO local_progress
                (channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url)
                VALUES ('local', 'video-v9', 420000, 600000, 1000, 0, 'Old film', NULL);
            INSERT INTO watch_history (item_id, watched_at, item_json)
                VALUES ('video-v9', 1000, '{\"id\":\"video-v9\"}');
            ",
        )
        .unwrap();
    }

    let store = LocalStore::open(&db_path).expect("v9 database opens and migrates");

    // Nothing is lost on the way: the signed-out view still holds the old rows.
    assert_eq!(
        store.get_progress("local", "video-v9").unwrap(),
        Some((420000, 600000))
    );
    assert_eq!(store.get_watch_history(10).unwrap().len(), 1);

    // The migrated rows sit in the empty scope, which no account reads.
    store.set_account_scope(&account_scope_key(SERVER_A, "alice"));
    assert_eq!(
        store.get_progress("local", "video-v9").unwrap(),
        None,
        "the first account must not inherit the pre-upgrade position"
    );
    assert!(store.get_watch_history(10).unwrap().is_empty());

    // Writing for the account leaves the anonymous row where it was.
    store
        .save_progress("local", "video-v9", 10_000, 600_000)
        .unwrap();
    store.set_account_scope("");
    assert_eq!(
        store.get_progress("local", "video-v9").unwrap(),
        Some((420000, 600000))
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
