//! Playback descriptors, stream URLs and range requests.

use super::test_support::*;
use super::*;

#[test]
fn test_client_rejects_cross_origin_stream_urls() {
    let client = AdultHubClient::new("http://localhost:8090").expect("client init");

    // Cross-origin absolute stream URL must be rejected
    let hostile = "https://malicious-cdn.com/api/v1/playback/stream/stolen";
    let res = client.resolve_stream_url(hostile);
    match res {
        Err(AdultHubError::OriginMismatch { expected, actual }) => {
            assert!(expected.contains("8090"));
            assert!(actual.contains("malicious-cdn.com"));
        }
        _ => panic!("Expected OriginMismatch error on cross-origin stream URL"),
    }

    // Same origin relative stream path resolves safely
    let rel_path = "/api/v1/playback/stream/telegram:vid_1";
    let resolved = client
        .resolve_stream_url(rel_path)
        .expect("resolve stream path");
    assert_eq!(
        resolved,
        "http://localhost:8090/api/v1/playback/stream/telegram:vid_1"
    );

    // Same origin absolute stream path resolves safely
    let same_origin = "http://localhost:8090/api/v1/playback/stream/telegram:vid_1";
    let resolved2 = client
        .resolve_stream_url(same_origin)
        .expect("resolve stream URL");
    assert_eq!(
        resolved2,
        "http://localhost:8090/api/v1/playback/stream/telegram:vid_1"
    );
}

#[test]
fn test_wire_get_playback_capabilities() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/playback/capabilities HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer ah_tok_stream_secret"));
        let body = r#"{
                "streaming_protocols": ["http_range_rfc7233"],
                "supported_containers": ["video/mp4", "video/webm", "video/x-matroska"],
                "seek_alignment_bytes": 1048576,
                "pinned_representation_required": true,
                "supports_head_requests": true
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            body.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("ah_tok_stream_secret");

    let caps = client
        .get_playback_capabilities()
        .expect("get capabilities");
    handle.join().unwrap();

    assert_eq!(caps.streaming_protocols, vec!["http_range_rfc7233"]);
    assert!(caps.pinned_representation_required);
    assert!(caps.supports_head_requests);
}

#[test]
fn test_wire_get_playback_descriptor() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/playback/renditions/telegram%3Avid_42 HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer ah_tok_stream_secret"));
        let body = r#"{
                "video_id": "telegram:vid_42",
                "stream_path": "/api/v1/playback/stream/telegram:vid_42",
                "mime_type": "video/mp4",
                "duration_seconds": 1800.0,
                "file_size_bytes": 500000000,
                "width": 1920,
                "height": 1080,
                "renditions": [
                    {
                        "id": "original",
                        "label": "Original Direct Play (1080p)",
                        "mime_type": "video/mp4",
                        "file_size_bytes": 500000000,
                        "width": 1920,
                        "height": 1080,
                        "is_default": true,
                        "stream_path": "/api/v1/playback/stream/telegram:vid_42"
                    }
                ]
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            body.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("ah_tok_stream_secret");

    let desc = client
        .get_playback_descriptor("telegram:vid_42")
        .expect("get descriptor");
    handle.join().unwrap();

    assert_eq!(desc.video_id, "telegram:vid_42");
    assert_eq!(
        desc.default_stream_path(),
        Some("/api/v1/playback/stream/telegram:vid_42")
    );
    assert_eq!(desc.renditions.len(), 1);
    assert!(desc.renditions[0].is_default);

    let full_stream_url = client
        .resolve_stream_url(desc.default_stream_path().unwrap())
        .expect("resolve stream");
    assert_eq!(
        full_stream_url,
        format!("{server_url}/api/v1/playback/stream/telegram:vid_42")
    );
}

#[test]
fn test_wire_build_stream_request_and_head() {
    let client = AdultHubClient::new("http://localhost:8090")
        .expect("client init")
        .with_token("ah_tok_test_auth");

    assert_eq!(
        client.auth_header_value().as_deref(),
        Some("Bearer ah_tok_test_auth")
    );

    // GET request with range
    let req_builder = client
        .build_stream_request(
            "/api/v1/playback/stream/telegram:vid_1",
            Some("bytes=0-1048575"),
        )
        .expect("build GET stream request");
    let req = req_builder.build().expect("build request");
    assert_eq!(req.method(), reqwest::Method::GET);
    assert_eq!(
        req.url().as_str(),
        "http://localhost:8090/api/v1/playback/stream/telegram:vid_1"
    );
    assert_eq!(
        req.headers()
            .get("authorization")
            .and_then(|h| h.to_str().ok()),
        Some("Bearer ah_tok_test_auth")
    );
    assert_eq!(
        req.headers().get("range").and_then(|h| h.to_str().ok()),
        Some("bytes=0-1048575")
    );

    // HEAD request without range
    let head_builder = client
        .build_head_stream_request("/api/v1/playback/stream/telegram:vid_1", None)
        .expect("build HEAD stream request");
    let head_req = head_builder.build().expect("build head request");
    assert_eq!(head_req.method(), reqwest::Method::HEAD);
    assert_eq!(head_req.headers().get("range"), None);
    assert_eq!(
        head_req
            .headers()
            .get("authorization")
            .and_then(|h| h.to_str().ok()),
        Some("Bearer ah_tok_test_auth")
    );

    // Cross origin rejected
    let hostile = client.build_stream_request("http://attacker.com/stream", None);
    assert!(matches!(hostile, Err(AdultHubError::OriginMismatch { .. })));
}

#[test]
fn test_reject_empty_or_whitespace_stream_path_and_prevent_bearer_request() {
    let client = AdultHubClient::new("http://localhost:8090")
        .expect("client init")
        .with_token("bearer_secret_123");

    // resolve_stream_url rejects empty and whitespace paths
    assert!(matches!(
        client.resolve_stream_url(""),
        Err(AdultHubError::InvalidUrl(_))
    ));
    assert!(matches!(
        client.resolve_stream_url("   "),
        Err(AdultHubError::InvalidUrl(_))
    ));
    assert!(matches!(
        client.resolve_stream_url("\t\n"),
        Err(AdultHubError::InvalidUrl(_))
    ));

    // build_stream_request refuses to build request for empty or whitespace paths
    let stream_empty = client.build_stream_request("", None);
    assert!(matches!(stream_empty, Err(AdultHubError::InvalidUrl(_))));

    let stream_ws = client.build_stream_request("   ", Some("bytes=0-100"));
    assert!(matches!(stream_ws, Err(AdultHubError::InvalidUrl(_))));

    // build_head_stream_request refuses to build request for empty or whitespace paths
    let head_empty = client.build_head_stream_request("", None);
    assert!(matches!(head_empty, Err(AdultHubError::InvalidUrl(_))));

    let head_ws = client.build_head_stream_request("  \t ", None);
    assert!(matches!(head_ws, Err(AdultHubError::InvalidUrl(_))));

    // PlaybackDescriptorDto: empty rendition paths filtered when selecting default
    let desc = PlaybackDescriptorDto {
        video_id: "vid_test".into(),
        stream_path: Some("   ".into()), // whitespace top-level path ignored
        mime_type: Some("video/mp4".into()),
        duration_seconds: Some(120.0),
        file_size_bytes: Some(1024),
        width: Some(1920),
        height: Some(1080),
        sources: Vec::new(),
        renditions: vec![
            PlaybackRenditionDto {
                id: "empty_default".into(),
                label: "Empty Default".into(),
                mime_type: Some("video/mp4".into()),
                file_size_bytes: None,
                width: None,
                height: None,
                is_default: true,
                stream_path: Some("".into()), // empty default stream_path
            },
            PlaybackRenditionDto {
                id: "ws_default".into(),
                label: "Whitespace Default".into(),
                mime_type: Some("video/mp4".into()),
                file_size_bytes: None,
                width: None,
                height: None,
                is_default: false,
                stream_path: Some("  \t ".into()), // whitespace stream_path
            },
            PlaybackRenditionDto {
                id: "valid_alt".into(),
                label: "Valid Alt (720p)".into(),
                mime_type: Some("video/mp4".into()),
                file_size_bytes: Some(512),
                width: Some(1280),
                height: Some(720),
                is_default: false,
                stream_path: Some("/api/v1/playback/stream/vid_test?rendition_id=valid_alt".into()),
            },
        ],
    };

    // Fallback correctly finds the first non-empty rendition path
    assert_eq!(
        desc.default_stream_path(),
        Some("/api/v1/playback/stream/vid_test?rendition_id=valid_alt")
    );

    // When all paths are empty, default_stream_path returns None
    let all_empty = PlaybackDescriptorDto {
        video_id: "vid_empty".into(),
        stream_path: None,
        mime_type: None,
        duration_seconds: None,
        file_size_bytes: None,
        width: None,
        height: None,
        sources: Vec::new(),
        renditions: vec![PlaybackRenditionDto {
            id: "r1".into(),
            label: "R1".into(),
            mime_type: None,
            file_size_bytes: None,
            width: None,
            height: None,
            is_default: true,
            stream_path: Some("".into()),
        }],
    };
    assert_eq!(all_empty.default_stream_path(), None);
}

#[test]
fn test_case_insensitive_url_resolution() {
    let client = AdultHubClient::new("http://localhost:8090").expect("client init");

    // Case-insensitive same-origin scheme and host in resolve_stream_url
    let upper_same_origin = "HTTP://localhost:8090/api/v1/playback/stream/vid_1";
    let res = client
        .resolve_stream_url(upper_same_origin)
        .expect("resolve same origin upper");
    assert_eq!(res, "http://localhost:8090/api/v1/playback/stream/vid_1");

    // Case-insensitive same-origin scheme in resolve_artwork_url
    let upper_art = "HTTP://localhost:8090/api/v1/artwork/video/1/poster";
    let art_res = client
        .resolve_artwork_url(upper_art)
        .expect("resolve art upper");
    assert_eq!(
        art_res,
        "http://localhost:8090/api/v1/artwork/video/1/poster"
    );

    // Case-insensitive cross-origin URL is rejected as OriginMismatch (not prepended to base)
    let hostile_upper = "HTTP://EVIL.COM/malicious_stream";
    let hostile_res = client.resolve_stream_url(hostile_upper);
    assert!(matches!(
        hostile_res,
        Err(AdultHubError::OriginMismatch { .. })
    ));

    let hostile_art = "HTTPS://EVIL.COM/malicious_art";
    let hostile_art_res = client.resolve_artwork_url(hostile_art);
    assert!(matches!(
        hostile_art_res,
        Err(AdultHubError::OriginMismatch { .. })
    ));
}

#[test]
fn test_playback_descriptor_urlencoding_special_characters() {
    let (server_url, handle) =
        spawn_mock_server(|line, _headers, _body| {
            assert!(line.starts_with(
                "GET /api/v1/playback/renditions/telegram%3Ach%231%3Avid%2042 HTTP/1.1"
            ));
            let body = r#"{
                "video_id": "telegram:ch#1:vid 42",
                "stream_path": "/api/v1/playback/stream/telegram:ch#1:vid 42",
                "renditions": []
            }"#;
            (
                200,
                vec![("Content-Type", "application/json")],
                body.to_string(),
            )
        });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let desc = client
        .get_playback_descriptor("telegram:ch#1:vid 42")
        .expect("descriptor");
    handle.join().unwrap();

    assert_eq!(desc.video_id, "telegram:ch#1:vid 42");
}

#[test]
fn test_wire_stream_get_with_range_and_auth() {
    let dummy_chunk = "0123456789abcdef"; // 16 bytes
    let (server_url, handle) = spawn_mock_server(move |line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/playback/stream/telegram:vid_206 HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer stream_secret_tok"));
        assert!(headers.contains("range: bytes=0-15"));

        (
            206,
            vec![
                ("Content-Range", "bytes 0-15/1048576"),
                ("Content-Type", "video/mp4"),
            ],
            dummy_chunk.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("stream_secret_tok");

    let res = client
        .build_stream_request(
            "/api/v1/playback/stream/telegram:vid_206",
            Some("bytes=0-15"),
        )
        .expect("build stream request")
        .send()
        .expect("send request");
    handle.join().unwrap();

    assert_eq!(res.status().as_u16(), 206);
    assert_eq!(
        res.headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes 0-15/1048576")
    );
    assert_eq!(
        res.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("video/mp4")
    );
    let body = res.text().expect("response text");
    assert_eq!(body, "0123456789abcdef");
}

#[test]
fn test_wire_stream_head_with_auth() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("HEAD /api/v1/playback/stream/telegram:vid_head HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer stream_secret_tok"));
        assert!(!headers.contains("range:"));

        (
            200,
            vec![
                ("Accept-Ranges", "bytes"),
                ("Content-Length", "104857600"),
                ("Content-Type", "video/mp4"),
            ],
            String::new(), // HEAD has empty body
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("stream_secret_tok");

    let res = client
        .build_head_stream_request("/api/v1/playback/stream/telegram:vid_head", None)
        .expect("build head request")
        .send()
        .expect("send head request");
    handle.join().unwrap();

    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(
        res.headers()
            .get("accept-ranges")
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert_eq!(
        res.headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("104857600")
    );
    assert!(res.bytes().expect("read bytes").is_empty());
}

#[test]
fn test_wire_stream_range_416() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/playback/stream/telegram:vid_416 HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer stream_secret_tok"));
        assert!(headers.contains("range: bytes=9999999-"));

        (
            416,
            vec![
                ("Content-Range", "bytes */1024"),
                ("Content-Type", "video/mp4"),
            ],
            String::new(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("stream_secret_tok");

    let res = client
        .build_stream_request(
            "/api/v1/playback/stream/telegram:vid_416",
            Some("bytes=9999999-"),
        )
        .expect("build stream request")
        .send()
        .expect("send request");
    handle.join().unwrap();

    assert_eq!(res.status().as_u16(), 416);
    assert_eq!(
        res.headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes */1024")
    );
}

#[test]
fn test_wire_redirect_302_307_308_never_forward_bearer_cross_origin() {
    for redirect_code in [302, 307, 308] {
        let (server_url, handle) = spawn_mock_server(move |_line, headers, _body| {
            assert!(headers.contains("authorization: Bearer secret_redirect_tok"));
            (
                redirect_code,
                vec![("Location", "https://evil-cross-origin.com/steal_token")],
                "Redirecting".to_string(),
            )
        });

        let client = AdultHubClient::new(&server_url)
            .expect("init client")
            .with_token("secret_redirect_tok");

        // Streaming request with redirect policy none: returns redirect response directly,
        // strictly preventing reqwest from following cross-origin or forwarding bearer token.
        let stream_res = client
            .build_stream_request("/api/v1/playback/stream/vid_red", None)
            .expect("build stream")
            .send()
            .expect("send request");
        handle.join().unwrap();

        assert_eq!(stream_res.status().as_u16(), redirect_code);
        assert_eq!(
            stream_res
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok()),
            Some("https://evil-cross-origin.com/steal_token")
        );
    }
}

#[test]
fn test_playback_descriptor_rendition_stream_path_resolution() {
    let desc = PlaybackDescriptorDto {
        video_id: "telegram:-100123:456:789".into(),
        stream_path: Some("/api/v1/playback/stream/telegram:-100123:456:789".into()),
        mime_type: Some("video/mp4".into()),
        duration_seconds: Some(120.0),
        file_size_bytes: Some(10485760),
        width: Some(1920),
        height: Some(1080),
        sources: Vec::new(),
        renditions: vec![
            PlaybackRenditionDto {
                id: "original".into(),
                label: "Original (1080p)".into(),
                mime_type: Some("video/mp4".into()),
                file_size_bytes: Some(10485760),
                width: Some(1920),
                height: Some(1080),
                is_default: true,
                stream_path: Some("/api/v1/playback/stream/telegram:-100123:456:789".into()),
            },
            PlaybackRenditionDto {
                id: "alt_720".into(),
                label: "720p".into(),
                mime_type: Some("video/mp4".into()),
                file_size_bytes: Some(5242880),
                width: Some(1280),
                height: Some(720),
                is_default: false,
                stream_path: Some(
                    "/api/v1/playback/stream/telegram:-100123:456:789?rendition_id=alt_720".into(),
                ),
            },
            PlaybackRenditionDto {
                id: "broken".into(),
                label: "Broken".into(),
                mime_type: Some("video/mp4".into()),
                file_size_bytes: None,
                width: None,
                height: None,
                is_default: false,
                stream_path: Some("   ".into()),
            },
        ],
    };

    // None or "original" resolves default stream path
    assert_eq!(
        desc.rendition_stream_path(None),
        Some("/api/v1/playback/stream/telegram:-100123:456:789")
    );
    assert_eq!(
        desc.rendition_stream_path(Some("original")),
        Some("/api/v1/playback/stream/telegram:-100123:456:789")
    );

    // Requested existing rendition resolves its stream path
    assert_eq!(
        desc.rendition_stream_path(Some("alt_720")),
        Some("/api/v1/playback/stream/telegram:-100123:456:789?rendition_id=alt_720")
    );

    // Non-existent rendition safely falls back to default
    assert_eq!(
        desc.rendition_stream_path(Some("nonexistent_480")),
        Some("/api/v1/playback/stream/telegram:-100123:456:789")
    );

    // Rendition with whitespace stream path safely falls back to default
    assert_eq!(
        desc.rendition_stream_path(Some("broken")),
        Some("/api/v1/playback/stream/telegram:-100123:456:789")
    );
}

#[test]
fn test_wire_prewarm_playback_stream() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert!(line.starts_with("POST /api/v1/playback/prewarm/telegram%3Avid_1 HTTP/1.1"));
        assert!(headers.contains("authorization: Bearer ah_tok_stream_secret"));
        (
            202,
            vec![("Content-Type", "application/json")],
            r#"{"status":"started","video_id":"telegram:vid_1"}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("ah_tok_stream_secret");

    client
        .prewarm_playback_stream("telegram:vid_1")
        .expect("prewarm accepted");
    handle.join().unwrap();
}

#[test]
fn test_prewarm_rejects_blank_video_id() {
    let client = AdultHubClient::new("http://localhost:8090").expect("client init");
    assert!(matches!(
        client.prewarm_playback_stream("  "),
        Err(AdultHubError::InvalidUrl(_))
    ));
}
