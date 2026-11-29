//! Login, refresh, revoke and error mapping.

use super::test_support::*;
use super::*;

#[test]
fn test_login_error_paths_unauthorized_and_invalid_url() {
    // Invalid URL policy rejection
    let invalid = AdultHubClient::new("ftp://invalid.host");
    assert!(matches!(invalid, Err(AdultHubError::InvalidUrl(_))));

    // 401 Unauthorized password login error path
    let (server_url, handle) = spawn_mock_server(|line, _headers, body| {
        assert!(line.starts_with("POST /api/v1/auth/login "));
        assert!(body.contains("\"username\":\"owner\""));
        (
            401,
            vec![("Content-Type", "application/problem+json")],
            r#"{"title": "Unauthorized", "detail": "Invalid username or password", "status": 401}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let secret_password = "wrong_pass_plaintext_should_not_leak_in_err";
    let err = client.login("owner", secret_password).unwrap_err();
    handle.join().unwrap();

    assert!(err.is_unauthorized());
    match err {
        AdultHubError::Unauthorized { status, message } => {
            assert_eq!(status, 401);
            assert!(message.contains("Invalid username or password"));
            assert!(!message.contains(secret_password));
        }
        other => panic!("Expected Unauthorized, got: {other:?}"),
    }
}

#[test]
fn test_wire_login_and_token_storage() {
    let (server_url, handle) = spawn_mock_server(|line, headers, body| {
        assert!(line.starts_with("POST /api/v1/auth/login HTTP/1.1"));
        assert!(headers.contains("content-type: application/json"));
        assert!(body.contains("\"username\":\"bob\""));
        assert!(body.contains("\"password\":\"secretpass\""));
        assert!(body.contains("\"device_name\":\"Living Room\""));

        let resp_body = r#"{
                "access_token": "ah_tok_12345",
                "token_type": "Bearer",
                "expires_in": 900,
                "refresh_token": "ah_ref_67890",
                "user": {
                    "id": "usr_99",
                    "username": "bob"
                }
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            resp_body.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    assert!(client.token().is_none());

    let res = client
        .login_with_device("bob", "secretpass", Some("Living Room"), Some("dev-1"))
        .expect("login");
    handle.join().unwrap();

    assert_eq!(res.access_token, "ah_tok_12345");
    assert_eq!(client.token().as_deref(), Some("ah_tok_12345"));
}

#[test]
fn test_wire_refresh_and_revoke_token() {
    // Test refresh
    let (server_url, handle) = spawn_mock_server(|line, _headers, body| {
        assert!(line.starts_with("POST /api/v1/auth/refresh HTTP/1.1"));
        assert!(body.contains("\"refresh_token\":\"ah_ref_old\""));
        let resp_body = r#"{
                "access_token": "ah_tok_new",
                "token_type": "Bearer",
                "expires_in": 900,
                "refresh_token": "ah_ref_new"
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            resp_body.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let refresh_res = client.refresh_token("ah_ref_old").expect("refresh");
    handle.join().unwrap();

    assert_eq!(refresh_res.access_token, "ah_tok_new");
    assert_eq!(refresh_res.refresh_token, "ah_ref_new");
    assert_eq!(refresh_res.expires_in, 900);
    assert_eq!(client.token().as_deref(), Some("ah_tok_new"));

    // Test revoke clears active token
    let (server_url2, handle2) = spawn_mock_server(|line, _headers, body| {
        assert!(line.starts_with("POST /api/v1/auth/revoke HTTP/1.1"));
        assert!(body.contains("\"refresh_token\":\"ah_ref_new\""));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"revoked": true}"#.to_string(),
        )
    });

    let client2 = AdultHubClient::new(&server_url2)
        .expect("init client")
        .with_token("ah_tok_new");
    assert_eq!(client2.token().as_deref(), Some("ah_tok_new"));

    let revoke_res = client2.revoke_token("ah_ref_new").expect("revoke");
    handle2.join().unwrap();

    assert!(revoke_res.revoked);
    assert!(client2.token().is_none());
}

#[test]
fn test_wire_regression_refresh_exact_real_api_response() {
    // Backend AuthRefreshResponseDTO strictly omits `user`.
    // Client must deserialize AuthRefreshResponse and update stored bearer token.
    let (server_url, handle) = spawn_mock_server(|line, _headers, body| {
        assert!(line.starts_with("POST /api/v1/auth/refresh HTTP/1.1"));
        assert!(body.contains("\"refresh_token\":\"ah_ref_old_rotated\""));
        let exact_real_backend_json = r#"{
                "access_token": "ah_tok_new_rotated",
                "token_type": "Bearer",
                "expires_in": 900,
                "refresh_token": "ah_ref_new_rotated"
            }"#;
        (
            200,
            vec![("Content-Type", "application/json")],
            exact_real_backend_json.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("ah_tok_old_token");

    assert_eq!(client.token().as_deref(), Some("ah_tok_old_token"));

    let refresh_res = client.refresh_token("ah_ref_old_rotated").expect("refresh");
    handle.join().unwrap();

    assert_eq!(refresh_res.access_token, "ah_tok_new_rotated");
    assert_eq!(refresh_res.refresh_token, "ah_ref_new_rotated");
    assert_eq!(refresh_res.token_type, "Bearer");
    assert_eq!(refresh_res.expires_in, 900);

    // Stored bearer token must be updated to the newly rotated access token
    assert_eq!(client.token().as_deref(), Some("ah_tok_new_rotated"));
    assert_eq!(
        client.auth_header_value().as_deref(),
        Some("Bearer ah_tok_new_rotated")
    );
}

#[test]
fn test_wire_error_mapping_401_404_429() {
    // Test 401 unauthorized
    let (server_url, handle) = spawn_mock_server(|_line, _headers, _body| {
        (
                401,
                vec![("Content-Type", "application/problem+json")],
                r#"{"title": "Unauthorized", "detail": "Invalid or expired access token", "status": 401}"#.to_string(),
            )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let err = client.get_catalog_videos(&Default::default()).unwrap_err();
    handle.join().unwrap();

    assert!(err.is_unauthorized());
    match err {
        AdultHubError::Unauthorized { status, message } => {
            assert_eq!(status, 401);
            assert!(message.contains("Invalid or expired access token"));
        }
        _ => panic!("Expected Unauthorized variant"),
    }

    // Test 404 not found
    let (server_url2, handle2) = spawn_mock_server(|_line, _headers, _body| {
        (
            404,
            vec![("Content-Type", "application/json")],
            r#"{"error": "Video not found"}"#.to_string(),
        )
    });

    let client2 = AdultHubClient::new(&server_url2).expect("init client");
    let err2 = client2.get_catalog_video_detail("missing_vid").unwrap_err();
    handle2.join().unwrap();

    match err2 {
        AdultHubError::NotFound(msg) => {
            assert!(msg.contains("Video not found"));
        }
        _ => panic!("Expected NotFound variant"),
    }

    // Test 429 rate limited
    let (server_url3, handle3) = spawn_mock_server(|_line, _headers, _body| {
        (
            429,
            vec![("Content-Type", "application/json")],
            r#"{"error": "Rate limit exceeded"}"#.to_string(),
        )
    });

    let client3 = AdultHubClient::new(&server_url3).expect("init client");
    let err3 = client3.login("user", "pass").unwrap_err();
    handle3.join().unwrap();

    assert!(err3.is_rate_limited());
    match err3 {
        AdultHubError::RateLimited(msg) => {
            assert!(msg.contains("Rate limit exceeded"));
        }
        _ => panic!("Expected RateLimited variant"),
    }
}

#[test]
fn test_wire_error_mapping_401_403_502() {
    // 401 Unauthorized with RFC 7807 problem details
    let (server_url1, handle1) = spawn_mock_server(|_line, _headers, _body| {
        (
                401,
                vec![("Content-Type", "application/problem+json")],
                r#"{"title": "Unauthorized", "detail": "Session token has expired", "status": 401, "code": "TOKEN_EXPIRED"}"#.to_string(),
            )
    });
    let client1 = AdultHubClient::new(&server_url1).expect("init client");
    let err1 = client1.get_playback_capabilities().unwrap_err();
    handle1.join().unwrap();
    assert!(err1.is_unauthorized());
    match err1 {
        AdultHubError::Unauthorized { status, message } => {
            assert_eq!(status, 401);
            assert!(message.contains("Session token has expired"));
        }
        other => panic!("Expected Unauthorized, got: {other:?}"),
    }

    // 403 Forbidden with RFC 7807 problem details
    let (server_url2, handle2) = spawn_mock_server(|_line, _headers, _body| {
        (
                403,
                vec![("Content-Type", "application/problem+json")],
                r#"{"title": "Forbidden", "detail": "Account is disabled", "status": 403, "code": "ACCOUNT_DISABLED"}"#.to_string(),
            )
    });
    let client2 = AdultHubClient::new(&server_url2).expect("init client");
    let err2 = client2.get_playback_capabilities().unwrap_err();
    handle2.join().unwrap();
    assert!(err2.is_unauthorized());
    match err2 {
        AdultHubError::Unauthorized { status, message } => {
            assert_eq!(status, 403);
            assert!(message.contains("Account is disabled"));
        }
        other => panic!("Expected Unauthorized, got: {other:?}"),
    }

    // 502 Bad Gateway with RFC 7807 problem details and code: SOURCE_UNAVAILABLE
    let (server_url3, handle3) = spawn_mock_server_n(3, |_attempt, _line, _headers, _body| {
        (
                502,
                vec![("Content-Type", "application/problem+json")],
                r#"{"title": "Source Unavailable", "detail": "All upstream candidates failed", "status": 502, "code": "SOURCE_UNAVAILABLE"}"#.to_string(),
            )
    });
    let client3 = AdultHubClient::new(&server_url3).expect("init client");
    let err3 = client3.get_playback_capabilities().unwrap_err();
    handle3.join().unwrap();
    match err3 {
        AdultHubError::Api {
            status,
            message,
            code,
        } => {
            assert_eq!(status, 502);
            assert!(message.contains("All upstream candidates failed"));
            assert_eq!(code.as_deref(), Some("SOURCE_UNAVAILABLE"));
        }
        other => panic!("Expected Api 502, got: {other:?}"),
    }
}
