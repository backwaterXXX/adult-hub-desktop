use super::*;
use rusqlite::params;

#[test]
fn vacuum_reclaims_pages_left_by_deletes() {
    let store = LocalStore::open_in_memory().unwrap();
    for i in 0..400 {
        store
            .add_search_query(&format!("query {i} with some padding text"))
            .unwrap();
    }
    assert_eq!(store.reclaimable_bytes().unwrap(), 0);

    store.clear_search_history().unwrap();
    assert!(
        store.reclaimable_bytes().unwrap() > 0,
        "deleting rows must leave free pages behind"
    );

    store.vacuum().unwrap();
    assert_eq!(store.reclaimable_bytes().unwrap(), 0);
}

#[test]
fn settings_crud() {
    let store = LocalStore::open_in_memory().unwrap();
    assert_eq!(store.get_setting("server_url").unwrap(), None);

    store
        .set_setting("server_url", "http://localhost:8090")
        .unwrap();
    assert_eq!(
        store.get_setting("server_url").unwrap().as_deref(),
        Some("http://localhost:8090")
    );

    store
        .set_setting("server_url", "https://example.com")
        .unwrap();
    assert_eq!(
        store.get_setting("server_url").unwrap().as_deref(),
        Some("https://example.com")
    );

    store.remove_setting("server_url").unwrap();
    assert_eq!(store.get_setting("server_url").unwrap(), None);
}

#[test]
fn search_history_ordering() {
    let store = LocalStore::open_in_memory().unwrap();
    store.add_search_query("query 1").unwrap();
    store.add_search_query("query 2").unwrap();
    store.add_search_query("query 1").unwrap(); // should bump to top

    let history = store.get_search_history(10).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0], "query 1");
    assert_eq!(history[1], "query 2");

    store.clear_search_history().unwrap();
    assert!(store.get_search_history(10).unwrap().is_empty());
}

#[test]
fn search_history_context_segregation() {
    let store = LocalStore::open_in_memory().unwrap();
    store
        .add_search_query_context("movies", "anal blonde")
        .unwrap();
    store
        .add_search_query_context("performers", "Eva Elfie")
        .unwrap();
    store
        .add_search_query_context("studios", "Brazzers")
        .unwrap();
    store
        .add_search_query_context("channels", "Private TG")
        .unwrap();

    // Each context has only its own query
    assert_eq!(
        store.get_search_history_context("movies", 5).unwrap(),
        vec!["anal blonde"]
    );
    assert_eq!(
        store.get_search_history_context("performers", 5).unwrap(),
        vec!["Eva Elfie"]
    );
    assert_eq!(
        store.get_search_history_context("studios", 5).unwrap(),
        vec!["Brazzers"]
    );
    assert_eq!(
        store.get_search_history_context("channels", 5).unwrap(),
        vec!["Private TG"]
    );

    // Clearing one context leaves the others intact
    store.clear_search_history_context("performers").unwrap();
    assert!(
        store
            .get_search_history_context("performers", 5)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.get_search_history_context("studios", 5).unwrap(),
        vec!["Brazzers"]
    );
    assert_eq!(
        store.get_search_history_context("movies", 5).unwrap(),
        vec!["anal blonde"]
    );
}

#[test]
fn progress_save_and_retrieve() {
    let store = LocalStore::open_in_memory().unwrap();
    assert_eq!(store.get_progress("ch1", "v1").unwrap(), None);

    store.save_progress("ch1", "v1", 15000, 60000).unwrap();
    let prog = store.get_progress("ch1", "v1").unwrap();
    assert_eq!(prog, Some((15000, 60000)));

    store.save_progress("ch1", "v1", 30000, 60000).unwrap();
    assert_eq!(
        store.get_progress("ch1", "v1").unwrap(),
        Some((30000, 60000))
    );
}

#[test]
fn credential_store_lifecycle() {
    let dir = std::env::temp_dir().join(format!("ah-storage-test-{}", uuid::Uuid::new_v4()));
    let store = CredentialStore::with_session_file(dir.join("session.json"));
    assert!(store.get().unwrap().is_none());

    let session = Session {
        server_url: "http://localhost:8090".into(),
        user_id: "u123".into(),
        username: "tester".into(),
        access_token: "tok456".into(),
        server_name: "TestServer".into(),
        refresh_token: None,
    };
    store.save(session.clone()).unwrap();
    let loaded = store.get().unwrap().unwrap();
    assert_eq!(loaded.username, "tester");
    assert_eq!(loaded.access_token, "tok456");

    store.clear().unwrap();
    assert!(store.get().unwrap().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

fn test_session(username: &str, token: &str) -> Session {
    Session {
        server_url: "https://hub.example".into(),
        user_id: format!("u-{username}"),
        username: username.into(),
        access_token: token.into(),
        server_name: "Adult Hub".into(),
        refresh_token: Some(format!("refresh-{token}")),
    }
}

#[test]
fn a_late_sign_in_does_not_overwrite_a_newer_one() {
    let dir = std::env::temp_dir().join(format!("ah-cred-signin-{}", uuid::Uuid::new_v4()));
    let store = CredentialStore::with_session_file(dir.join("session.json"));

    let alice = test_session("alice", "tok_alice");
    let bob = test_session("bob", "tok_bob");
    let carol = test_session("carol", "tok_carol");

    // Two attempts started while signed out; the faster one (Bob) wins and the
    // slower one is told it lost instead of taking the store back.
    assert!(store.save_if_unchanged(None, bob.clone()).unwrap());
    assert!(!store.save_if_unchanged(None, alice.clone()).unwrap());
    assert_eq!(store.get().unwrap().unwrap().username, "bob");

    // An attempt that started from Bob's session may replace it.
    assert!(store.save_if_unchanged(Some(&bob), carol.clone()).unwrap());
    assert_eq!(store.get().unwrap().unwrap().username, "carol");

    // Bob is no longer the current session, so his late write is refused even
    // though his own attempt was a legitimate one.
    assert!(!store.save_if_unchanged(Some(&bob), bob.clone()).unwrap());
    assert_eq!(store.get().unwrap().unwrap().username, "carol");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn imported_resolver_url_must_be_plain_http_base() {
    assert!(validate_imported_resolver_url("https://resolver.example.com").is_ok());
    assert!(validate_imported_resolver_url("http://192.168.1.5:8080/base").is_ok());
    assert!(validate_imported_resolver_url("javascript:alert(1)").is_err());
    assert!(validate_imported_resolver_url("https://user:pw@host.example").is_err());
    assert!(validate_imported_resolver_url("https://host.example/?token=x").is_err());
    assert!(validate_imported_resolver_url("https://host.example/#frag").is_err());
}

#[cfg(unix)]
#[test]
fn session_file_and_database_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("ah-storage-perm-{}", uuid::Uuid::new_v4()));
    let session_file = dir.join("session.json");
    let store = CredentialStore::with_session_file(session_file.clone());
    store
        .save(Session {
            server_url: "http://localhost:8090".into(),
            user_id: "u1".into(),
            username: "tester".into(),
            access_token: "tok".into(),
            server_name: String::new(),
            refresh_token: None,
        })
        .unwrap();
    let mode = std::fs::metadata(&session_file)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);

    // A database created with lax permissions is tightened on open.
    let db_path = dir.join("store.db");
    std::fs::write(&db_path, b"").unwrap();
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let _ = LocalStore::open(&db_path).unwrap();
    let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(db_mode, 0o600);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn local_store_session_and_device_id() {
    let store = LocalStore::open_in_memory().unwrap();
    assert!(store.load_legacy_session().unwrap().is_none());

    let session = Session {
        server_url: "https://my.server.local:8920".into(),
        user_id: "user-abc".into(),
        username: "adult_fan".into(),
        access_token: "secret-token-xyz".into(),
        server_name: "My Server".into(),
        refresh_token: None,
    };
    store
        .set_setting("session_server_url", &session.server_url)
        .unwrap();
    store
        .set_setting("session_user_id", &session.user_id)
        .unwrap();
    store
        .set_setting("session_username", &session.username)
        .unwrap();
    store
        .set_setting("session_access_token", &session.access_token)
        .unwrap();
    store
        .set_setting("session_server_name", &session.server_name)
        .unwrap();

    let loaded = store
        .load_legacy_session()
        .unwrap()
        .expect("legacy session loaded");
    assert_eq!(loaded.server_url, "https://my.server.local:8920");
    assert_eq!(loaded.user_id, "user-abc");
    assert_eq!(loaded.username, "adult_fan");
    assert_eq!(loaded.access_token, "secret-token-xyz");
    assert_eq!(loaded.server_name, "My Server");

    store.clear_session().unwrap();
    assert!(store.load_legacy_session().unwrap().is_none());

    let dev_id1 = store.get_or_create_device_id().unwrap();
    assert!(!dev_id1.is_empty());
    let dev_id2 = store.get_or_create_device_id().unwrap();
    assert_eq!(dev_id1, dev_id2);
}

#[test]
fn telegram_progress_lifecycle() {
    let store = LocalStore::open_in_memory().unwrap();
    assert!(store.get_telegram_progress("vid_101").unwrap().is_none());

    let rec = TelegramProgressRecord {
        provider_video_id: "vid_101".into(),
        channel_id: Some("chan_tg".into()),
        position_ms: 45_000,
        duration_ms: 120_000,
        title: "Test Scene 101".into(),
        thumbnail_url: Some("http://thumb/101.jpg".into()),
        is_played: false,
        updated_at: 1000,
    };
    assert_eq!(rec.progress_fraction(), 0.375);
    store.save_telegram_progress(&rec).unwrap();

    let loaded = store
        .get_telegram_progress("vid_101")
        .unwrap()
        .expect("record found");
    assert_eq!(loaded.provider_video_id, "vid_101");
    assert_eq!(loaded.channel_id.as_deref(), Some("chan_tg"));
    assert_eq!(loaded.position_ms, 45_000);
    assert_eq!(loaded.duration_ms, 120_000);
    assert_eq!(loaded.title, "Test Scene 101");
    assert_eq!(
        loaded.thumbnail_url.as_deref(),
        Some("http://thumb/101.jpg")
    );
    assert!(!loaded.is_played);

    // Mark played
    store
        .mark_telegram_played("vid_101", true, None, None, None)
        .unwrap();
    let loaded2 = store
        .get_telegram_progress("vid_101")
        .unwrap()
        .expect("record found");
    assert!(loaded2.is_played);
    assert_eq!(loaded2.position_ms, 0);
    assert_eq!(loaded2.title, "Test Scene 101");

    let all = store.get_all_telegram_progress(10).unwrap();
    assert_eq!(all.len(), 1);

    store.clear_telegram_progress("vid_101").unwrap();
    assert!(store.get_telegram_progress("vid_101").unwrap().is_none());

    store.save_telegram_progress(&rec).unwrap();
    assert!(!store.get_all_telegram_progress(10).unwrap().is_empty());
    store.clear_all_progress().unwrap();
    assert!(store.get_all_telegram_progress(10).unwrap().is_empty());
}

#[test]
fn telegram_progress_normalizes_prefixed_keys() {
    let store = LocalStore::open_in_memory().unwrap();
    let provider_ref = "-1001618765010:315:5377541844798282037";

    assert_eq!(
        normalize_telegram_provider_id(&format!("telegram:{provider_ref}")),
        provider_ref
    );
    assert_eq!(
        normalize_telegram_provider_id(&format!("telegram:telegram:{provider_ref}")),
        provider_ref
    );
    assert_eq!(normalize_telegram_provider_id(provider_ref), provider_ref);

    // The same material saved through three spellings keeps one row.
    for id in [
        provider_ref.to_string(),
        format!("telegram:{provider_ref}"),
        format!("telegram:telegram:{provider_ref}"),
    ] {
        let rec = TelegramProgressRecord {
            provider_video_id: id,
            channel_id: Some("telegram".into()),
            position_ms: 98_000,
            duration_ms: 254_000,
            title: "Screwed 1".into(),
            thumbnail_url: None,
            is_played: false,
            updated_at: 2000,
        };
        store.save_telegram_progress(&rec).unwrap();
    }

    let all = store.get_all_telegram_progress(10).unwrap();
    assert_eq!(all.len(), 1, "one row per material: {all:?}");
    assert_eq!(all[0].provider_video_id, provider_ref);

    // Any spelling finds the row, and the returned key is canonical.
    for probe in [
        provider_ref.to_string(),
        format!("telegram:{provider_ref}"),
        format!("telegram:telegram:{provider_ref}"),
    ] {
        let loaded = store
            .get_telegram_progress(&probe)
            .unwrap()
            .expect("row found");
        assert_eq!(loaded.provider_video_id, provider_ref);
        assert_eq!(loaded.position_ms, 98_000);
    }

    store
        .clear_telegram_progress(&format!("telegram:{provider_ref}"))
        .unwrap();
    assert!(store.get_telegram_progress(provider_ref).unwrap().is_none());
}

#[test]
fn telegram_progress_reads_legacy_doubled_rows() {
    let store = LocalStore::open_in_memory().unwrap();
    let provider_ref = "-1001618765010:141:5337054953330449443";
    let doubled = format!("telegram:telegram:{provider_ref}");

    // Rows written by older builds sit in the database under the doubled
    // spelling; a canonical lookup still has to find them.
    {
        let conn = store.conn().unwrap();
        conn.execute(
                "INSERT INTO local_progress (channel_id, video_id, position_ms, duration_ms, updated_at, is_played, title, thumbnail_url)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, NULL)",
                params!["telegram", doubled, 347_500i64, 416_000i64, 3_000i64, "Screwed 1"],
            )
            .unwrap();
    }

    let loaded = store
        .get_telegram_progress(provider_ref)
        .unwrap()
        .expect("legacy row found");
    assert_eq!(loaded.provider_video_id, provider_ref);
    assert_eq!(loaded.position_ms, 347_500);

    let all = store.get_all_telegram_progress(10).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].provider_video_id, provider_ref);

    // Saving under the canonical key replaces the legacy spelling.
    let rec = TelegramProgressRecord {
        provider_video_id: provider_ref.into(),
        channel_id: Some("telegram".into()),
        position_ms: 350_000,
        duration_ms: 416_000,
        title: "Screwed 1".into(),
        thumbnail_url: None,
        is_played: false,
        updated_at: 4_000,
    };
    store.save_telegram_progress(&rec).unwrap();

    let all = store.get_all_telegram_progress(10).unwrap();
    assert_eq!(all.len(), 1, "legacy row collapsed: {all:?}");
    assert_eq!(all[0].position_ms, 350_000);
    assert_eq!(all[0].provider_video_id, provider_ref);
}

#[test]
fn phash_jobs_persistence() {
    let store = LocalStore::open_in_memory().unwrap();
    assert!(
        store
            .get_phash_job("resolver-a:user-a", "telegram:-1001:2:3")
            .unwrap()
            .is_none()
    );

    let job1 = StoredPhashJob {
        resolver_scope: "resolver-a:user-a".into(),
        video_id: "telegram:-1001:2:3".into(),
        job_id: Some("job_abc".into()),
        state: "queued".into(),
        error_code: None,
        duration_us: Some(120_000_000),
        updated_at: 1000,
        poll_count: 0,
        observing_since_ms: 0,
    };
    store.save_phash_job(&job1).unwrap();

    let loaded = store
        .get_phash_job("resolver-a:user-a", "telegram:-1001:2:3")
        .unwrap()
        .expect("job loaded");
    assert_eq!(loaded.job_id.as_deref(), Some("job_abc"));
    assert_eq!(loaded.state, "queued");
    assert_eq!(loaded.duration_us, Some(120_000_000));

    // Update state to done
    let job_updated = StoredPhashJob {
        resolver_scope: "resolver-a:user-a".into(),
        video_id: "telegram:-1001:2:3".into(),
        job_id: Some("job_abc".into()),
        state: "done".into(),
        error_code: None,
        duration_us: Some(120_000_000),
        updated_at: 2000,
        poll_count: 3,
        observing_since_ms: 1_700_000_000_000,
    };
    store.save_phash_job(&job_updated).unwrap();
    let loaded2 = store
        .get_phash_job("resolver-a:user-a", "telegram:-1001:2:3")
        .unwrap()
        .expect("job updated");
    assert_eq!(loaded2.state, "done");
    // The observation budget survives a reload: an app restart must continue the
    // poll count instead of resetting it.
    assert_eq!(loaded2.poll_count, 3);
    assert_eq!(loaded2.observing_since_ms, 1_700_000_000_000);

    let all = store.get_phash_jobs_for_scope("resolver-a:user-a").unwrap();
    assert_eq!(all.len(), 1);

    store
        .remove_phash_job("resolver-a:user-a", "telegram:-1001:2:3")
        .unwrap();
    assert!(
        store
            .get_phash_job("resolver-a:user-a", "telegram:-1001:2:3")
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_phash_jobs_for_scope("resolver-a:user-a")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn hidden_channels_and_excluded_tags_lifecycle() {
    let store = LocalStore::open_in_memory().unwrap();

    // Hidden channels
    assert!(store.get_hidden_channels().unwrap().is_empty());
    store.hide_channel("chan_1").unwrap();
    store.hide_channel("chan_2").unwrap();
    store.hide_channel("chan_1").unwrap(); // deduplication
    assert_eq!(
        store.get_hidden_channels().unwrap(),
        vec!["chan_1", "chan_2"]
    );

    store.unhide_channel("chan_1").unwrap();
    assert_eq!(store.get_hidden_channels().unwrap(), vec!["chan_2"]);

    // Excluded tags
    assert!(store.get_excluded_tags().unwrap().is_empty());
    store.exclude_tag("BDSM").unwrap();
    store.exclude_tag("Anal").unwrap();
    store.exclude_tag("bdsm").unwrap(); // case-insensitive deduplication
    assert_eq!(store.get_excluded_tags().unwrap(), vec!["BDSM", "Anal"]);

    store.remove_excluded_tag("bdsm").unwrap();
    assert_eq!(store.get_excluded_tags().unwrap(), vec!["Anal"]);

    // Selected channel persistence
    assert_eq!(store.get_selected_channel().unwrap(), None);
    store.set_selected_channel(Some("THE G BUNKER")).unwrap();
    assert_eq!(
        store.get_selected_channel().unwrap(),
        Some("THE G BUNKER".into())
    );
    // "All Channels" must never be saved as selected single channel
    store.set_selected_channel(Some("All Channels")).unwrap();
    assert_eq!(store.get_selected_channel().unwrap(), None);
    store.set_selected_channel(Some("Channel A")).unwrap();
    assert_eq!(
        store.get_selected_channel().unwrap(),
        Some("Channel A".into())
    );
    store.set_selected_channel(None).unwrap();
    assert_eq!(store.get_selected_channel().unwrap(), None);
}

#[test]
fn test_session_refresh_token_serde_and_persistence() {
    // Backward-compatibility: legacy JSON without refresh_token deserializes with None
    let legacy_json = r#"{
            "server_url": "https://adulthub.example:8090",
            "user_id": "usr_99",
            "username": "tester",
            "access_token": "tok_123",
            "server_name": "Adult Hub"
        }"#;
    let legacy: Session = serde_json::from_str(legacy_json).expect("deserialize legacy session");
    assert_eq!(legacy.refresh_token, None);

    // Session with refresh_token serializes and deserializes cleanly
    let active = Session {
        server_url: "https://adulthub.example:8090".into(),
        user_id: "usr_99".into(),
        username: "tester".into(),
        access_token: "tok_fresh".into(),
        server_name: "Adult Hub".into(),
        refresh_token: Some("ah_ref_secret_123".into()),
    };
    let serialized = serde_json::to_string(&active).expect("serialize session");
    assert!(serialized.contains("ah_ref_secret_123"));
    let roundtrip: Session = serde_json::from_str(&serialized).expect("roundtrip session");
    assert_eq!(
        roundtrip.refresh_token.as_deref(),
        Some("ah_ref_secret_123")
    );

    // CredentialStore persistence cycle with refresh_token
    let cred_dir = std::env::temp_dir().join(format!("ah-cred-rt-{}", uuid::Uuid::new_v4()));
    let store = CredentialStore::with_session_file(cred_dir.join("session.json"));
    store
        .save(active.clone())
        .expect("save session with refresh token");
    let loaded = store.get().expect("get session").expect("session exists");
    assert_eq!(loaded.access_token, "tok_fresh");
    assert_eq!(loaded.refresh_token.as_deref(), Some("ah_ref_secret_123"));

    let _ = std::fs::remove_dir_all(&cred_dir);
}

#[test]
#[cfg(unix)]
fn test_linux_session_file_permissions_and_atomic_write() {
    use std::os::unix::fs::PermissionsExt;

    let cred_dir = std::env::temp_dir().join(format!("ah-cred-perm-{}", uuid::Uuid::new_v4()));
    let session_file = cred_dir.join("session.json");
    let store = CredentialStore::with_session_file(session_file.clone());

    let session = Session {
        server_url: "https://adulthub.example:8090".into(),
        user_id: "usr_harden".into(),
        username: "tester".into(),
        access_token: "tok_secure".into(),
        server_name: "Adult Hub".into(),
        refresh_token: Some("ah_ref_harden".into()),
    };

    store.save(session).expect("save session");

    let meta = std::fs::metadata(&session_file).expect("session file exists");
    let mode = meta.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "Session file must be strictly owner read/write (0600), got {:04o}",
        mode
    );

    // Verify loaded session preserves 0600
    let loaded = store.get().expect("get session").expect("session present");
    assert_eq!(loaded.username, "tester");

    let meta2 = std::fs::metadata(&session_file).expect("session file exists");
    assert_eq!(meta2.permissions().mode() & 0o777, 0o600);

    let _ = std::fs::remove_dir_all(&cred_dir);
}
