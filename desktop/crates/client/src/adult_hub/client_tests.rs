//! Client construction, origin policy, redaction, retries and the in-flight guard.

use super::test_support::*;
use super::*;

#[test]
fn test_client_initialization_and_slash_safety() {
    let client = AdultHubClient::new("http://127.0.0.1:8090/").expect("client init");
    assert_eq!(client.base_url(), "http://127.0.0.1:8090");
    assert_eq!(client.origin(), "http://127.0.0.1:8090");

    // Leading and trailing slash variations must build the exact same URL
    let u1 = client.build_url("/api/v1/version").unwrap();
    let u2 = client.build_url("api/v1/version").unwrap();
    assert_eq!(u1.as_str(), "http://127.0.0.1:8090/api/v1/version");
    assert_eq!(u2.as_str(), "http://127.0.0.1:8090/api/v1/version");
}

#[test]
fn test_client_rejects_untrusted_origins() {
    let client = AdultHubClient::new("http://localhost:8090").expect("client init");

    // Attempting to resolve artwork with cross-origin URL must fail
    let hostile = "https://evil.com/api/v1/artwork/fake";
    let res = client.resolve_artwork_url(hostile);
    match res {
        Err(AdultHubError::OriginMismatch { expected, actual }) => {
            assert!(expected.contains("8090"));
            assert!(actual.contains("evil.com"));
        }
        _ => panic!("Expected OriginMismatch error"),
    }

    // Same origin artwork must resolve
    let local_art = "http://localhost:8090/api/v1/artwork/video/123/poster";
    assert_eq!(
        client.resolve_artwork_url(local_art).unwrap(),
        "http://localhost:8090/api/v1/artwork/video/123/poster"
    );

    // Relative artwork path must resolve against client origin
    let rel_art = "/api/v1/artwork/video/123/poster";
    assert_eq!(
        client.resolve_artwork_url(rel_art).unwrap(),
        "http://localhost:8090/api/v1/artwork/video/123/poster"
    );

    // Same-origin URL with embedded credentials / userinfo must be rejected
    assert!(matches!(
        client
            .resolve_artwork_url("http://user:pass@localhost:8090/api/v1/artwork/video/123/poster"),
        Err(AdultHubError::InvalidUrl(_))
    ));
    assert!(matches!(
        client.resolve_stream_url("http://user:pass@localhost:8090/api/v1/playback/stream/123"),
        Err(AdultHubError::InvalidUrl(_))
    ));
}

#[test]
fn test_sensitive_credentials_and_tokens_are_redacted() {
    let req = LoginRequest {
        username: "alice",
        password: "super_secret_password_123",
        device_name: Some("Desktop"),
        device_id: Some("desk-1"),
    };
    let req_debug = format!("{req:?}");
    assert!(!req_debug.contains("super_secret_password_123"));
    assert!(req_debug.contains("[REDACTED]"));
    assert!(req_debug.contains("alice"));

    let token_resp = AuthTokenResponse {
        access_token: "ah_tok_secret_access_123".into(),
        token_type: "Bearer".into(),
        expires_in: 900,
        refresh_token: "ah_ref_secret_refresh_456".into(),
        user: ClientUserDto {
            id: "usr_1".into(),
            username: "alice".into(),
        },
    };
    let token_debug = format!("{token_resp:?}");
    assert!(!token_debug.contains("ah_tok_secret_access_123"));
    assert!(!token_debug.contains("ah_ref_secret_refresh_456"));
    assert!(token_debug.contains("[REDACTED]"));

    let refresh_resp = AuthRefreshResponse {
        access_token: "ah_tok_secret_access_789".into(),
        token_type: "Bearer".into(),
        expires_in: 900,
        refresh_token: "ah_ref_secret_refresh_999".into(),
    };
    let refresh_resp_debug = format!("{refresh_resp:?}");
    assert!(!refresh_resp_debug.contains("ah_tok_secret_access_789"));
    assert!(!refresh_resp_debug.contains("ah_ref_secret_refresh_999"));
    assert!(refresh_resp_debug.contains("[REDACTED]"));

    let refresh_req = RefreshTokenRequest {
        refresh_token: "ah_ref_secret_refresh_456",
    };
    let refresh_debug = format!("{refresh_req:?}");
    assert!(!refresh_debug.contains("ah_ref_secret_refresh_456"));
    assert!(refresh_debug.contains("[REDACTED]"));

    let client = AdultHubClient::new("http://127.0.0.1:8090")
        .unwrap()
        .with_token("ah_tok_super_secret");
    let client_debug = format!("{client:?}");
    assert!(!client_debug.contains("ah_tok_super_secret"));
    assert!(client_debug.contains("has_token: true"));
}

#[test]
fn test_wire_refuses_to_follow_untrusted_redirects() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with("GET /api/v1/version HTTP/1.1"));
        (
            302,
            vec![("Location", "https://untrusted-site.com/hijack")],
            "Redirecting".to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let res = client.discover_version();
    handle.join().unwrap();

    // With redirect policy none, 302 is returned as an Api error or status rather than
    // forwarding headers to the redirect location.
    match res {
        Err(AdultHubError::Api { status, .. }) => {
            assert_eq!(status, 302);
        }
        Err(e) => panic!("Expected Api 302, got: {e:?}"),
        Ok(_) => panic!("Expected error on 302, got success"),
    }
}

#[test]
fn test_long_stream_request_config_without_sleeping() {
    let client = AdultHubClient::new("http://localhost:8090")
        .expect("client init")
        .with_token("stream_tok");

    // Verify clients are distinct
    assert!(!std::ptr::eq(client.api_client(), client.stream_client()));

    // Ordinary stream requests built with build_stream_request have no per-request timeout capping playback
    let get_req = client
        .build_stream_request(
            "/api/v1/playback/stream/telegram:vid_long",
            Some("bytes=0-"),
        )
        .expect("build stream get")
        .build()
        .expect("build get req");
    assert_eq!(get_req.timeout(), None);

    let head_req = client
        .build_head_stream_request("/api/v1/playback/stream/telegram:vid_long", None)
        .expect("build stream head")
        .build()
        .expect("build head req");
    assert_eq!(head_req.timeout(), None);
}

#[test]
fn test_serialization_error_mapping_on_malformed_json() {
    let (server_url, handle) = spawn_mock_server(|_line, _headers, _body| {
        // Returns 200 OK with malformed JSON body
        (
            200,
            vec![("Content-Type", "application/json")],
            "{malformed-json-here".to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let res = client.discover_version();
    handle.join().unwrap();

    match res {
        Err(AdultHubError::Serialization(e)) => {
            assert!(!e.to_string().is_empty());
        }
        other => panic!("Expected AdultHubError::Serialization, got: {other:?}"),
    }
}

#[test]
fn adult_hub_error_retryability() {
    assert!(AdultHubError::RateLimited("slow down".into()).is_retryable());
    assert!(
        AdultHubError::Api {
            status: 500,
            message: "Internal Server Error".into(),
            code: None,
        }
        .is_retryable()
    );
    assert!(
        AdultHubError::Api {
            status: 502,
            message: "Bad Gateway".into(),
            code: None,
        }
        .is_retryable()
    );
    assert!(
        AdultHubError::Api {
            status: 503,
            message: "Service Unavailable".into(),
            code: None,
        }
        .is_retryable()
    );

    assert!(
        !AdultHubError::Api {
            status: 400,
            message: "Bad Request".into(),
            code: None,
        }
        .is_retryable()
    );
    assert!(
        !AdultHubError::Unauthorized {
            status: 401,
            message: "Unauthorized".into(),
        }
        .is_retryable()
    );
    assert!(!AdultHubError::NotFound("missing".into()).is_retryable());
    assert!(!AdultHubError::Conflict("conflict".into()).is_retryable());
    assert!(!AdultHubError::InvalidUrl("bad".into()).is_retryable());
}

#[test]
fn test_wire_get_retries_transient_503_and_succeeds() {
    let (server_url, handle) = spawn_mock_server_n(2, |attempt, _line, _headers, _body| {
        if attempt == 0 {
            (
                503,
                vec![("Content-Type", "application/json")],
                r#"{"error": "temporary overload"}"#.to_string(),
            )
        } else {
            (
                200,
                vec![("Content-Type", "application/json")],
                r#"{"streaming_protocols":["http"],"supported_containers":["mp4"]}"#.to_string(),
            )
        }
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let caps = client
        .get_playback_capabilities()
        .expect("retry after 503 should succeed");
    handle.join().unwrap();
    assert_eq!(caps.supported_containers, vec!["mp4"]);
}

#[test]
fn test_wire_discover_version() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.starts_with("GET /api/v1/version HTTP/1.1"));
        let body = r#"{
                "api_version": "1.0.0",
                "supported_versions": ["1.0.0"],
                "server_version": "0.4.15",
                "status": "ok",
                "capabilities": {"desktop_api": true},
                "endpoints": {"auth": "/api/v1/auth", "catalog": "/api/v1/catalog"}
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            body.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let res = client.discover_version().expect("discover version");
    handle.join().unwrap();

    assert_eq!(res.api_version, "1.0.0");
    assert_eq!(res.server_version, "0.4.15");
    assert!(res.has_capability("desktop_api"));
}

#[test]
fn test_in_flight_guard_concurrent_deduplication() {
    let guard = InFlightGuard::new();
    let key = "telegram:-100123:456:789";

    assert!(!guard.is_in_flight(key));

    // First click acquires slot
    let slot1 = guard.acquire(key);
    assert!(slot1.is_some());
    assert!(guard.is_in_flight(key));

    // Rapid second click for same item fails to acquire
    let slot2 = guard.acquire(key);
    assert!(slot2.is_none());
    assert!(guard.is_in_flight(key));

    // Different item can still acquire independently
    let other_slot = guard.acquire("telegram:-100999:111:222");
    assert!(other_slot.is_some());
    assert!(guard.is_in_flight("telegram:-100999:111:222"));

    // When first slot is dropped (async operation completes), slot is freed
    drop(slot1);
    assert!(!guard.is_in_flight(key));

    // Subsequent click for first item can now acquire successfully
    let slot3 = guard.acquire(key);
    assert!(slot3.is_some());
    assert!(guard.is_in_flight(key));
}
