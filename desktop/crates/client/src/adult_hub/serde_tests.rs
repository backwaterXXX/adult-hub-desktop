//! Wire payload deserialization.

use super::*;

#[test]
fn test_deserializes_version_discovery() {
    let raw = r#"{
            "api_version": "1.0.0",
            "supported_versions": ["1.0.0"],
            "server_version": "0.4.15",
            "status": "ok",
            "capabilities": {
                "desktop_api": true,
                "direct_play": false,
                "user_state": false,
                "tv_pairing": false,
                "transcoding": false
            },
            "endpoints": {
                "auth": "/api/v1/auth",
                "catalog": "/api/v1/catalog"
            }
        }"#;

    let dto: ApiVersionResponse = serde_json::from_str(raw).expect("parse discovery");
    assert_eq!(dto.api_version, "1.0.0");
    assert!(dto.is_ok());
    assert!(dto.supports_version("1.0.0"));
    assert!(!dto.supports_version("2.0.0"));
    assert!(dto.has_capability("desktop_api"));
    assert!(!dto.has_capability("direct_play"));
    assert_eq!(
        dto.endpoints.get("auth").map(|s| s.as_str()),
        Some("/api/v1/auth")
    );
}

#[test]
fn test_deserializes_auth_token_response() {
    let raw = r#"{
            "access_token": "ah_tok_9f8a8b12c4d5e6f7a8b9c0d1e2f3a4b5",
            "token_type": "Bearer",
            "expires_in": 900,
            "refresh_token": "ah_ref_3d2c1b0a9f8e7d6c5b4a3a2b1c0d",
            "user": {
                "id": "usr_01h8a9bc4d5e6f7a8b9c0d1e2f",
                "username": "viewer"
            }
        }"#;

    let dto: AuthTokenResponse = serde_json::from_str(raw).expect("parse auth");
    assert_eq!(dto.access_token, "ah_tok_9f8a8b12c4d5e6f7a8b9c0d1e2f3a4b5");
    assert_eq!(dto.refresh_token, "ah_ref_3d2c1b0a9f8e7d6c5b4a3a2b1c0d");
    assert_eq!(dto.user.username, "viewer");
    assert_eq!(dto.expires_in, 900);
}

#[test]
fn test_deserializes_auth_refresh_response() {
    let raw = r#"{
            "access_token": "ah_tok_rotated_access",
            "token_type": "Bearer",
            "expires_in": 900,
            "refresh_token": "ah_ref_rotated_refresh"
        }"#;

    let dto: AuthRefreshResponse = serde_json::from_str(raw).expect("parse refresh response");
    assert_eq!(dto.access_token, "ah_tok_rotated_access");
    assert_eq!(dto.token_type, "Bearer");
    assert_eq!(dto.expires_in, 900);
    assert_eq!(dto.refresh_token, "ah_ref_rotated_refresh");
}

#[test]
fn test_deserializes_catalog_videos_and_detail() {
    let raw = r#"{
            "items": [
                {
                    "id": "telegram:-100123456789:456:789012",
                    "title": "Summer Heat Episode 1",
                    "duration_seconds": 1845,
                    "release_date": "2026-05-12",
                    "date_added": "2026-10-01T14:30:00Z",
                    "studio": "Dragon Media",
                    "plot": "Outdoor action scene.",
                    "categories": ["Twinks", "Bareback"],
                    "tags": ["Pool", "Outdoor"],
                    "performers": [
                        {
                            "id": "stashdb:8c01d932-4412-4217-91a1-fbf56976f571",
                            "name": "Alex Frost",
                            "photo_url": "/api/v1/artwork/performer/stashdb:8c01d932-4412-4217-91a1-fbf56976f571"
                        }
                    ],
                    "poster_url": "/api/v1/artwork/video/telegram:-100123456789:456:789012/poster",
                    "backdrop_url": "/api/v1/artwork/video/telegram:-100123456789:456:789012/backdrop",
                    "file_size_bytes": 1450234890,
                    "width": 1920,
                    "height": 1080,
                    "is_hd": true,
                    "user_state": {
                        "is_favorite": true,
                        "position_seconds": 450,
                        "played_percentage": 24.38,
                        "is_played": false
                    }
                }
            ],
            "total_count": 1,
            "offset": 0,
            "limit": 50,
            "has_more": false
        }"#;

    let page: PaginatedVideosResponse = serde_json::from_str(raw).expect("parse videos page");
    assert_eq!(page.total_count, 1);
    assert_eq!(page.items.len(), 1);
    let item = &page.items[0];
    assert_eq!(item.id, "telegram:-100123456789:456:789012");
    assert_eq!(item.title, "Summer Heat Episode 1");
    assert_eq!(item.duration_seconds, 1845);
    assert_eq!(item.performers.len(), 1);
    assert_eq!(item.performers[0].name, "Alex Frost");
    assert_eq!(
        item.user_state.as_ref().and_then(|s| s.is_favorite),
        Some(true)
    );
    assert_eq!(
        item.user_state.as_ref().and_then(|s| s.position_seconds),
        Some(450)
    );
}

#[test]
fn test_deserializes_catalog_channels() {
    let raw = r#"{
            "items": [
                {
                    "id": "-100123456789",
                    "title": "Studio Channel Alpha",
                    "description": "Primary release channel.",
                    "video_count": 342,
                    "icon_url": "/api/v1/artwork/channel/-100123456789",
                    "is_enabled": true
                }
            ],
            "total_count": 1,
            "offset": 0,
            "limit": 50,
            "has_more": false
        }"#;

    let channels: PaginatedChannelsResponse = serde_json::from_str(raw).expect("parse channels");
    assert_eq!(channels.total_count, 1);
    assert_eq!(channels.items.len(), 1);
    assert_eq!(channels.items[0].id, "-100123456789");
    assert_eq!(channels.items[0].video_count, 342);
    assert!(channels.items[0].is_enabled);
}

#[test]
fn test_deserializes_rfc7807_problem_details() {
    let raw = r#"{
            "type": "https://adulthub.media/errors/video-source-unavailable",
            "title": "Video Source Unavailable",
            "status": 502,
            "detail": "None of the registered sources could be reached.",
            "code": "SOURCE_UNAVAILABLE"
        }"#;

    let prob: ProblemDetails = serde_json::from_str(raw).expect("parse problem details");
    assert_eq!(prob.title.as_deref(), Some("Video Source Unavailable"));
    assert_eq!(
        prob.detail.as_deref(),
        Some("None of the registered sources could be reached.")
    );
    assert_eq!(prob.code.as_deref(), Some("SOURCE_UNAVAILABLE"));
}

#[test]
fn test_deserializes_playback_capabilities() {
    let raw = r#"{
            "streaming_protocols": ["http_range_rfc7233"],
            "supported_containers": ["video/mp4", "video/webm", "video/x-matroska"],
            "seek_alignment_bytes": 1048576,
            "pinned_representation_required": true,
            "supports_head_requests": true
        }"#;

    let caps: PlaybackCapabilities = serde_json::from_str(raw).expect("parse capabilities");
    assert_eq!(caps.streaming_protocols, vec!["http_range_rfc7233"]);
    assert!(caps.pinned_representation_required);
    assert!(caps.supports_head_requests);
    assert_eq!(caps.seek_alignment_bytes, Some(1048576));
    // A server that announces no recommendation stays absent, not zeroed.
    assert_eq!(caps.adaptive_buffering, None);
}

/// The advice object has to survive the DTO: it used to be dropped on
/// deserialization, which is why no client could act on it.
#[test]
fn test_deserializes_playback_capabilities_buffer_advice() {
    let raw = r#"{
            "streaming_protocols": ["http_range_rfc7233"],
            "supported_containers": ["video/mp4"],
            "pinned_representation_required": false,
            "supports_head_requests": true,
            "adaptive_buffering": {
                "recommended_profile": "low_memory",
                "max_buffer_ms": 15000,
                "rebuffer_ms": 2500,
                "reason": "memory_pressure"
            }
        }"#;

    let caps: PlaybackCapabilities = serde_json::from_str(raw).expect("parse capabilities");
    let advice = caps
        .adaptive_buffering
        .expect("the advice object reaches the player crate");
    assert_eq!(advice["max_buffer_ms"].as_u64(), Some(15_000));
    assert_eq!(advice["rebuffer_ms"].as_u64(), Some(2_500));
    assert_eq!(advice["reason"].as_str(), Some("memory_pressure"));
}

#[test]
fn test_deserializes_playback_descriptor() {
    let raw = r#"{
            "video_id": "telegram:canonical_vid_1",
            "stream_path": "/api/v1/playback/stream/telegram:canonical_vid_1",
            "mime_type": "video/mp4",
            "duration_seconds": 3600.0,
            "file_size_bytes": 1450234890,
            "width": 1920,
            "height": 1080,
            "renditions": [
                {
                    "id": "original",
                    "label": "Original Direct Play (1080p)",
                    "mime_type": "video/mp4",
                    "file_size_bytes": 1450234890,
                    "width": 1920,
                    "height": 1080,
                    "is_default": true,
                    "stream_path": "/api/v1/playback/stream/telegram:canonical_vid_1"
                },
                {
                    "id": "alt_720",
                    "label": "Telegram Alternate Stream (720p)",
                    "mime_type": "video/mp4",
                    "file_size_bytes": 720112400,
                    "width": 1280,
                    "height": 720,
                    "is_default": false,
                    "stream_path": "/api/v1/playback/stream/telegram:canonical_vid_1?rendition_id=alt_720"
                }
            ]
        }"#;

    let desc: PlaybackDescriptorDto = serde_json::from_str(raw).expect("parse descriptor");
    assert_eq!(desc.video_id, "telegram:canonical_vid_1");
    assert_eq!(
        desc.default_stream_path(),
        Some("/api/v1/playback/stream/telegram:canonical_vid_1")
    );
    assert_eq!(desc.renditions.len(), 2);

    let alt = desc.rendition_by_id("alt_720").expect("find alt");
    assert_eq!(alt.height, Some(720));
    assert!(!alt.is_default);
}
