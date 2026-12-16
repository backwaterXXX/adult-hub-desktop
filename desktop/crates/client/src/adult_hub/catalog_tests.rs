//! Catalog videos, channels, query construction and item mapping.

use super::test_support::*;
use super::*;
use crate::models::TvItem;

#[test]
fn test_wire_catalog_videos_and_detail_with_bearer_token() {
    // Browse videos
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/catalog/videos?offset=10&limit=25&sort=duration&channel_id=-100&q=pool HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer my_active_token"));

        let resp_body = r#"{
                "items": [
                    {
                        "id": "vid_1",
                        "title": "Pool Party",
                        "duration_seconds": 1200,
                        "categories": ["Party"],
                        "tags": ["Pool"],
                        "performers": []
                    }
                ],
                "total_count": 100,
                "offset": 10,
                "limit": 25,
                "has_more": true
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            resp_body.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init")
        .with_token("my_active_token");

    let q = CatalogVideosQuery {
        offset: Some(10),
        limit: Some(25),
        sort: Some("duration"),
        channel_id: Some("-100"),
        q: Some("pool"),
        ..Default::default()
    };
    let res = client.get_catalog_videos(&q).expect("query videos");
    handle.join().unwrap();

    assert_eq!(res.total_count, 100);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].title, "Pool Party");

    // Detail video
    let (server_url2, handle2) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/catalog/videos/telegram%3A-100%3A456 HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer my_active_token"));

        let resp_body = r#"{
                "id": "telegram:-100:456",
                "title": "Summer Heat",
                "duration_seconds": 1800,
                "performers": []
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            resp_body.to_string(),
        )
    });

    let client2 = AdultHubClient::new(&server_url2)
        .expect("init")
        .with_token("my_active_token");
    let detail = client2
        .get_catalog_video_detail("telegram:-100:456")
        .expect("video detail");
    handle2.join().unwrap();

    assert_eq!(detail.id, "telegram:-100:456");
    assert_eq!(detail.title, "Summer Heat");
}

#[test]
fn test_wire_catalog_channels_and_detail() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(
            line.starts_with("GET /api/v1/catalog/channels?limit=10&sort=video_count HTTP/1.1")
        );
        assert!(headers.contains("authorization: Bearer tok_channels"));

        let resp_body = r#"{
                "items": [
                    {
                        "id": "-100123",
                        "title": "Alpha Channel",
                        "video_count": 55,
                        "is_enabled": true
                    }
                ],
                "total_count": 1,
                "offset": 0,
                "limit": 10,
                "has_more": false
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            resp_body.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init")
        .with_token("tok_channels");

    let q = CatalogChannelsQuery {
        limit: Some(10),
        sort: Some("video_count"),
        ..Default::default()
    };
    let channels = client.get_catalog_channels(&q).expect("query channels");
    handle.join().unwrap();

    assert_eq!(channels.items.len(), 1);
    assert_eq!(channels.items[0].id, "-100123");
    assert_eq!(channels.items[0].video_count, 55);

    // Detail channel
    let (server_url2, handle2) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/catalog/channels/-100123 HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer tok_channels"));

        let resp_body = r#"{
                "id": "-100123",
                "title": "Alpha Channel",
                "video_count": 55,
                "is_enabled": true
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            resp_body.to_string(),
        )
    });

    let client2 = AdultHubClient::new(&server_url2)
        .expect("init")
        .with_token("tok_channels");
    let ch = client2
        .get_catalog_channel_detail("-100123")
        .expect("channel detail");
    handle2.join().unwrap();

    assert_eq!(ch.id, "-100123");
    assert_eq!(ch.video_count, 55);
}

#[test]
fn test_catalog_video_item_to_tv_item_mapping() {
    let video_item = CatalogVideoItem {
        id: "telegram:chan_1:msg_42:uid_abc".to_string(),
        title: "Canonical Video Title".to_string(),
        duration_seconds: 120,
        release_date: Some("2026-11-20".to_string()),
        date_added: Some("2026-11-21T10:00:00Z".to_string()),
        studio: Some("Studio Prime".to_string()),
        plot: Some("A canonical test plot summary.".to_string()),
        categories: vec!["HD".to_string(), "Action".to_string()],
        tags: vec!["tag1".to_string()],
        performers: vec![PerformerRefDto {
            id: "perf_1".to_string(),
            name: "Actor One".to_string(),
            photo_url: Some("/api/v1/artwork/actor1.jpg".to_string()),
        }],
        poster_url: Some("/api/v1/artwork/poster.jpg".to_string()),
        backdrop_url: Some("/api/v1/artwork/backdrop.jpg".to_string()),
        file_size_bytes: Some(104857600),
        width: Some(1920),
        height: Some(1080),
        is_hd: Some(true),
        bitrate_kbps: Some(12034),
        quality: Some("high".to_string()),
        user_state: Some(CatalogVideoUserStateDto {
            is_favorite: Some(true),
            position_seconds: Some(60),
            played_percentage: Some(50.0),
            is_played: Some(false),
            last_watched_at: None,
        }),
        reasons: Vec::new(),
    };

    let tv_item = TvItem::from(video_item);
    assert_eq!(tv_item.id, "telegram:chan_1:msg_42:uid_abc");
    assert_eq!(tv_item.title, "Canonical Video Title");
    assert_eq!(tv_item.source_provider.as_deref(), Some("telegram"));
    assert_eq!(
        tv_item.provider_video_id.as_deref(),
        Some("telegram:chan_1:msg_42:uid_abc")
    );
    assert_eq!(
        tv_item.overview.as_deref(),
        Some("A canonical test plot summary.")
    );
    assert_eq!(tv_item.year, Some(2026));
    assert_eq!(tv_item.runtime_ticks, Some(120 * 10_000_000));
    assert_eq!(tv_item.genres, vec!["HD", "Action"]);
    assert_eq!(tv_item.tags, vec!["tag1"]);
    assert_eq!(tv_item.studios, vec!["Studio Prime"]);
    assert_eq!(tv_item.people.len(), 1);
    assert_eq!(tv_item.people[0].name, "Actor One");
    assert_eq!(
        tv_item.people[0].primary_image_tag.as_deref(),
        Some("/api/v1/artwork/actor1.jpg")
    );
    assert_eq!(
        tv_item.primary_image_tag.as_deref(),
        Some("/api/v1/artwork/poster.jpg")
    );
    assert_eq!(
        tv_item.backdrop_image_tag.as_deref(),
        Some("/api/v1/artwork/backdrop.jpg")
    );
    assert!(tv_item.is_favorite);
    assert!(!tv_item.is_played);
    assert_eq!(tv_item.playback_position_ticks, 60 * 10_000_000);
    assert_eq!(tv_item.played_percentage, Some(50.0));
    assert_eq!(tv_item.file_size_bytes, Some(104857600));
    assert_eq!(tv_item.width, Some(1920));
    assert_eq!(tv_item.height, Some(1080));
}

#[test]
fn performer_item_carries_the_artwork_provider() {
    let item: TvItem = PerformerItemDto {
        id: "perf-1".to_string(),
        name: "Performer One".to_string(),
        photo_url: Some("/api/v1/artwork/performer/perf-1/photo".to_string()),
        video_count: Some(12),
    }
    .into();

    assert_eq!(item.source_provider.as_deref(), Some("adult_hub"));
    assert_eq!(
        item.primary_image_tag.as_deref(),
        Some("/api/v1/artwork/performer/perf-1/photo")
    );
    assert!(item.genres.iter().any(|tag| tag == "__adult_hub_performer"));
    assert_eq!(item.child_count, Some(12));
}

#[test]
fn test_catalog_videos_sort_query_construction_and_supported_values() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with("GET /api/v1/catalog/videos?offset=0&limit=16&sort=latest "));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 16, "has_more": false}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let query = CatalogVideosQuery {
        offset: Some(0),
        limit: Some(16),
        sort: Some("latest"),
        ..Default::default()
    };
    let resp = client.get_videos(&query).expect("query videos");
    handle.join().unwrap();
    assert_eq!(resp.total_count, 0);
    assert_eq!(resp.items.len(), 0);
}

#[test]
fn test_catalog_videos_quality_query_and_response_fields() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with("GET /api/v1/catalog/videos?offset=0&limit=16&quality=high "));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items":[{"id":"vid-hq","title":"HQ title","duration_seconds":60,"quality":"high","bitrate_kbps":12034,"width":3840,"height":2160,"is_hd":true}],"total_count":1,"offset":0,"limit":16,"has_more":false}"#
                .to_string(),
        )
    });
    let client = AdultHubClient::new(&server_url).expect("init client");
    let query = CatalogVideosQuery {
        offset: Some(0),
        limit: Some(16),
        quality: Some("high"),
        ..Default::default()
    };
    let response = client.get_videos(&query).expect("query videos");
    handle.join().unwrap();

    assert_eq!(response.items.len(), 1);
    let item = &response.items[0];
    assert_eq!(item.quality.as_deref(), Some("high"));
    assert_eq!(item.bitrate_kbps, Some(12034));
    assert_eq!(item.width, Some(3840));
    assert_eq!(item.is_hd, Some(true));
}

#[test]
fn test_catalog_videos_direction_query_construction() {
    // Test "asc"
    let (server_url_asc, handle_asc) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with(
            "GET /api/v1/catalog/videos?offset=0&limit=16&sort=latest&direction=asc "
        ));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 16, "has_more": false}"#
                .to_string(),
        )
    });
    let client_asc = AdultHubClient::new(&server_url_asc).expect("init client");
    let query_asc = CatalogVideosQuery {
        offset: Some(0),
        limit: Some(16),
        sort: Some("latest"),
        direction: Some("asc"),
        ..Default::default()
    };
    let resp_asc = client_asc.get_videos(&query_asc).expect("query videos");
    handle_asc.join().unwrap();
    assert_eq!(resp_asc.total_count, 0);

    // Test "desc"
    let (server_url_desc, handle_desc) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with(
            "GET /api/v1/catalog/videos?offset=0&limit=16&sort=title&direction=desc "
        ));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 16, "has_more": false}"#
                .to_string(),
        )
    });
    let client_desc = AdultHubClient::new(&server_url_desc).expect("init client");
    let query_desc = CatalogVideosQuery {
        offset: Some(0),
        limit: Some(16),
        sort: Some("title"),
        direction: Some("desc"),
        ..Default::default()
    };
    let resp_desc = client_desc.get_videos(&query_desc).expect("query videos");
    handle_desc.join().unwrap();
    assert_eq!(resp_desc.total_count, 0);

    // Test omitted direction preserves query without direction parameter
    let (server_url_none, handle_none) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with("GET /api/v1/catalog/videos?offset=0&limit=16&sort=latest "));
        assert!(!line.contains("direction="));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 16, "has_more": false}"#
                .to_string(),
        )
    });
    let client_none = AdultHubClient::new(&server_url_none).expect("init client");
    let query_none = CatalogVideosQuery {
        offset: Some(0),
        limit: Some(16),
        sort: Some("latest"),
        direction: None,
        ..Default::default()
    };
    let resp_none = client_none.get_videos(&query_none).expect("query videos");
    handle_none.join().unwrap();
    assert_eq!(resp_none.total_count, 0);
}

#[test]
fn test_catalog_videos_401_unauthorized_detection() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with("GET /api/v1/catalog/videos"));
        (
            401,
            vec![("Content-Type", "application/problem+json")],
            r#"{"title": "Unauthorized", "detail": "Session token expired", "status": 401}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let query = CatalogVideosQuery::default();
    let err = client.get_catalog_videos(&query).unwrap_err();
    handle.join().unwrap();

    assert!(err.is_unauthorized());
    match err {
        AdultHubError::Unauthorized { status, message } => {
            assert_eq!(status, 401);
            assert!(message.contains("Session token expired"));
        }
        other => panic!("Expected Unauthorized, got {other:?}"),
    }
}

#[test]
fn test_wire_similar_videos_encodes_id_and_uses_token() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with(
            "GET /api/v1/catalog/videos/telegram%3A-100%3A456/similar?limit=8 HTTP/1.1"
        ));
        assert!(headers.contains("authorization: Bearer my_active_token"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items":[{"id":"other","title":"Other","duration_seconds":1}]}"#.to_string(),
        )
    });
    let client = AdultHubClient::new(&server_url)
        .unwrap()
        .with_token("my_active_token");
    let response = client.get_similar_videos("telegram:-100:456", 8).unwrap();
    handle.join().unwrap();
    assert_eq!(response.items[0].id, "other");
}
