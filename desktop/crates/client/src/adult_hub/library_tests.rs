//! Watch progress and favourites endpoints.

use super::test_support::*;
use super::*;
use crate::models::TvItem;

#[test]
fn test_watch_progress_get_and_put_endpoints() {
    // 1. Test GET 200 OK
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/user/watch/telegram%3Avid-100"));
        assert!(headers.contains("authorization: Bearer test_token"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{
                    "video_id": "telegram:vid-100",
                    "position_seconds": 450,
                    "duration_seconds": 1800,
                    "played_percentage": 25.0,
                    "is_played": false,
                    "last_watched_at": "2026-11-22T19:00:00Z"
                }"#
            .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("test_token");
    let progress = client
        .get_watch_progress("telegram:vid-100")
        .expect("get progress")
        .expect("should be some");
    handle.join().unwrap();

    assert_eq!(progress.video_id, "telegram:vid-100");
    assert_eq!(progress.position_seconds, 450);
    assert_eq!(progress.duration_seconds, 1800);
    assert_eq!(progress.played_percentage, 25.0);
    assert!(!progress.is_played);

    // 2. Test GET 404 Not Found returns Ok(None)
    let (server_url_404, handle_404) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with("GET /api/v1/user/watch/telegram%3Avid-notfound"));
        (
            404,
            vec![("Content-Type", "application/problem+json")],
            r#"{"title": "Not Found", "status": 404}"#.to_string(),
        )
    });

    let client_404 = AdultHubClient::new(&server_url_404)
        .expect("init client")
        .with_token("test_token");
    let progress_none = client_404
        .get_watch_progress("telegram:vid-notfound")
        .expect("get progress 404");
    handle_404.join().unwrap();
    assert!(progress_none.is_none());

    // 3. Test PUT 200 OK
    let (server_url_put, handle_put) = spawn_mock_server(|line, headers, body| {
        assert!(line.starts_with("PUT /api/v1/user/watch/telegram%3Avid-100"));
        assert!(headers.contains("authorization: Bearer test_token"));
        assert!(body.contains(r#""position_seconds":500"#));
        assert!(body.contains(r#""duration_seconds":1800"#));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"ok": true}"#.to_string(),
        )
    });

    let client_put = AdultHubClient::new(&server_url_put)
        .expect("init client")
        .with_token("test_token");
    let put_req = WatchProgressUpsertRequest {
        position_seconds: 500,
        duration_seconds: 1800,
        is_played: false,
        played_percentage: Some(27.78),
        last_watched_at: None,
    };
    let put_res = client_put
        .put_watch_progress("telegram:vid-100", &put_req)
        .expect("put progress");
    handle_put.join().unwrap();
    assert!(put_res.ok);

    // 4. Test DELETE 200 OK
    let (server_url_del, handle_del) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("DELETE /api/v1/user/watch/telegram%3Avid-100"));
        assert!(headers.contains("authorization: Bearer test_token"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"deleted": true}"#.to_string(),
        )
    });

    let client_del = AdultHubClient::new(&server_url_del)
        .expect("init client")
        .with_token("test_token");
    let del_res = client_del
        .delete_watch_progress("telegram:vid-100")
        .expect("delete progress");
    handle_del.join().unwrap();
    assert!(del_res);
}

#[test]
fn test_favorites_wire_auth_crud_and_user_state_mapping() {
    // 1. GET /api/v1/user/favorites/{video_id}
    let (server_url_status, handle_status) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/user/favorites/telegram%3Avid-fav-1"));
        assert!(headers.contains("authorization: Bearer token_fav_123"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"video_id": "telegram:vid-fav-1", "is_favorite": true}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url_status)
        .expect("init client")
        .with_token("token_fav_123");
    let status_res = client
        .get_favorite_status("telegram:vid-fav-1")
        .expect("get fav status");
    handle_status.join().unwrap();
    assert_eq!(status_res.video_id.as_deref(), Some("telegram:vid-fav-1"));
    assert!(status_res.is_favorite);

    // 2. PUT /api/v1/user/favorites/{video_id}
    let (server_url_add, handle_add) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("PUT /api/v1/user/favorites/telegram%3Avid-fav-1"));
        assert!(headers.contains("authorization: Bearer token_fav_123"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"video_id": "telegram:vid-fav-1", "is_favorite": true}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url_add)
        .expect("init client")
        .with_token("token_fav_123");
    let add_res = client.add_favorite("telegram:vid-fav-1").expect("add fav");
    handle_add.join().unwrap();
    assert!(add_res.is_favorite);

    // 3. DELETE /api/v1/user/favorites/{video_id}
    let (server_url_rem, handle_rem) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("DELETE /api/v1/user/favorites/telegram%3Avid-fav-1"));
        assert!(headers.contains("authorization: Bearer token_fav_123"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"video_id": "telegram:vid-fav-1", "is_favorite": false}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url_rem)
        .expect("init client")
        .with_token("token_fav_123");
    let rem_res = client
        .remove_favorite("telegram:vid-fav-1")
        .expect("remove fav");
    handle_rem.join().unwrap();
    assert!(!rem_res.is_favorite);

    // 4. GET /api/v1/user/favorites?offset=10&limit=25
    let (server_url_list, handle_list) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/user/favorites?offset=10&limit=25"));
        assert!(headers.contains("authorization: Bearer token_fav_123"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{
                    "items": [
                        {
                            "id": "telegram:fav-vid-canonical",
                            "title": "Favorite Scene 1",
                            "duration_seconds": 1200,
                            "user_state": {
                                "is_favorite": true,
                                "position_seconds": 300,
                                "played_percentage": 25.0,
                                "is_played": false
                            }
                        }
                    ],
                    "total_count": 1,
                    "offset": 10,
                    "limit": 25,
                    "has_more": false
                }"#
            .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url_list)
        .expect("init client")
        .with_token("token_fav_123");
    let list_res = client
        .get_favorites(Some(10), Some(25), None, None)
        .expect("get favorites list");
    handle_list.join().unwrap();
    assert_eq!(list_res.total_count, 1);
    assert_eq!(list_res.items.len(), 1);
    assert!(!list_res.has_more());

    // 5. User state mapping to TvItem
    let cat_item = list_res.items.into_iter().next().unwrap();
    let tv_item = TvItem::from(cat_item);
    assert_eq!(tv_item.id, "telegram:fav-vid-canonical");
    assert!(tv_item.is_favorite);
    assert_eq!(tv_item.playback_position_ticks, 3_000_000_000);
    assert!(!tv_item.is_played);

    // Test user_state is_favorite=false mapping
    let non_fav_item = CatalogVideoItem {
        id: "vid-2".into(),
        title: "Non Fav".into(),
        duration_seconds: 100,
        release_date: None,
        date_added: None,
        studio: None,
        plot: None,
        categories: vec![],
        tags: vec![],
        performers: vec![],
        poster_url: None,
        backdrop_url: None,
        file_size_bytes: None,
        width: None,
        height: None,
        is_hd: None,
        bitrate_kbps: None,
        quality: None,
        user_state: Some(CatalogVideoUserStateDto {
            is_favorite: Some(false),
            position_seconds: None,
            played_percentage: None,
            is_played: None,
            last_watched_at: None,
        }),
        reasons: Vec::new(),
    };
    let tv_non_fav = TvItem::from(non_fav_item);
    assert!(!tv_non_fav.is_favorite);

    // 6. Test CatalogVideosQuery with is_favorite
    let (server_url_query, handle_query) = spawn_mock_server(|line, headers, _body| {
        assert!(line.contains("is_favorite=true"));
        assert!(headers.contains("authorization: Bearer token_fav_123"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 50, "has_more": false}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url_query)
        .expect("init client")
        .with_token("token_fav_123");
    let q = CatalogVideosQuery {
        is_favorite: Some(true),
        ..Default::default()
    };
    let _ = client.get_videos(&q).expect("query with is_favorite");
    handle_query.join().unwrap();
}

#[test]
fn test_favorites_wire_query_sort_and_direction() {
    let (server_url, handle) =
        spawn_mock_server(|line, headers, _body| {
            assert!(line.starts_with(
                "GET /api/v1/user/favorites?offset=0&limit=50&sort=latest&direction=asc"
            ));
            assert!(headers.contains("authorization: Bearer tok_sort_test"));
            (
                200,
                vec![("Content-Type", "application/json")],
                r#"{
                    "items": [],
                    "total_count": 0,
                    "offset": 0,
                    "limit": 50,
                    "has_more": false
                }"#
                .to_string(),
            )
        });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("tok_sort_test");
    let res = client
        .get_favorites(Some(0), Some(50), Some("latest"), Some("asc"))
        .expect("get favorites with sort and direction");
    handle.join().unwrap();
    assert_eq!(res.total_count, 0);
    assert!(!res.has_more());
}
