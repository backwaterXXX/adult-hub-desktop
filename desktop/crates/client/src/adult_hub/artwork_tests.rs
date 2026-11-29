//! Artwork URLs and artwork byte downloads.

use super::test_support::*;
use super::*;

#[test]
fn test_artwork_url_construction_and_prefix_preservation() {
    let client = AdultHubClient::new("http://localhost:8090/custom_prefix").expect("client init");

    // Video artwork helper encodes video_id and preserves configured prefix
    let vid_url = client
        .get_video_artwork_url("telegram:-100123:456:789", "poster")
        .expect("video artwork url");
    assert_eq!(
        vid_url,
        "http://localhost:8090/custom_prefix/api/v1/artwork/video/telegram%3A-100123%3A456%3A789/poster"
    );

    // Performer artwork helper encodes performer_id and preserves prefix
    let perf_url = client
        .get_performer_artwork_url("stashdb:8c01d932-4412-4217-91a1-fbf56976f571")
        .expect("performer artwork url");
    assert_eq!(
        perf_url,
        "http://localhost:8090/custom_prefix/api/v1/artwork/performer/stashdb%3A8c01d932-4412-4217-91a1-fbf56976f571"
    );

    // Channel artwork helper encodes channel_id and preserves prefix
    let chan_url = client
        .get_channel_artwork_url("-100123456789")
        .expect("channel artwork url");
    assert_eq!(
        chan_url,
        "http://localhost:8090/custom_prefix/api/v1/artwork/channel/-100123456789"
    );

    // Reject unsupported artwork kind and traversal in kind
    assert!(matches!(
        client.get_video_artwork_url("telegram:1", "invalid_kind"),
        Err(AdultHubError::InvalidUrl(_))
    ));
    assert!(matches!(
        client.get_video_artwork_url("telegram:1", "../../etc/passwd"),
        Err(AdultHubError::InvalidUrl(_))
    ));

    // Reject dot/dot-dot segments in build_url
    assert!(matches!(
        client.build_url("api/v1/../etc/passwd"),
        Err(AdultHubError::InvalidUrl(_))
    ));
    assert!(matches!(
        client.build_url("api/v1/./poster"),
        Err(AdultHubError::InvalidUrl(_))
    ));
}

#[test]
fn test_artwork_wire_get_bytes_with_bearer_token() {
    let fake_bytes = b"test-fake-artwork-binary-bytes-data".to_vec();
    let (server_url, handle) = spawn_mock_server(move |line, headers, _body| {
        assert!(line.starts_with("GET /api/v1/artwork/video/v1/poster HTTP/1.1"));
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("authorization: bearer ah_test_token_art")
        );
        (
            200,
            vec![("Content-Type", "image/jpeg")],
            "test-fake-artwork-binary-bytes-data".to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("ah_test_token_art");

    let bytes = client
        .get_artwork_bytes("/api/v1/artwork/video/v1/poster")
        .expect("fetch artwork bytes");
    handle.join().unwrap();
    assert_eq!(bytes, fake_bytes);
}

#[test]
fn test_artwork_wire_error_mappings() {
    // 404 Not Found mapping
    let (server_url_404, handle_404) = spawn_mock_server(|_line, _headers, _body| {
        (
            404,
            vec![("Content-Type", "application/json")],
            r#"{"error": "Artwork not found", "code": "ARTWORK_NOT_FOUND"}"#.to_string(),
        )
    });
    let client_404 = AdultHubClient::new(&server_url_404).expect("init client");
    let res_404 = client_404.get_artwork_bytes("/api/v1/artwork/video/absent/poster");
    handle_404.join().unwrap();
    assert!(matches!(res_404, Err(AdultHubError::NotFound(_))));

    // 401 Unauthorized mapping
    let (server_url_401, handle_401) = spawn_mock_server(|_line, _headers, _body| {
        (
            401,
            vec![("Content-Type", "application/json")],
            r#"{"error": "Bearer token required"}"#.to_string(),
        )
    });
    let client_401 = AdultHubClient::new(&server_url_401).expect("init client");
    let res_401 = client_401.get_artwork_bytes("/api/v1/artwork/video/v1/poster");
    handle_401.join().unwrap();
    assert!(matches!(
        res_401,
        Err(AdultHubError::Unauthorized { status: 401, .. })
    ));

    // PayloadTooLarge mapping when Content-Length exceeds MAX_IMAGE_BYTES (10 MB)
    let (server_url_large, handle_large) = spawn_mock_server(|_line, _headers, _body| {
        (
            200,
            vec![
                ("Content-Type", "image/jpeg"),
                ("Content-Length", "10485761"),
            ],
            "fake".to_string(),
        )
    });
    let client_large = AdultHubClient::new(&server_url_large).expect("init client");
    let res_large = client_large.get_artwork_bytes("/api/v1/artwork/video/v1/poster");
    handle_large.join().unwrap();
    assert!(matches!(
        res_large,
        Err(AdultHubError::PayloadTooLarge { limit: 10485760 })
    ));

    // Oversized error body (e.g. 100 KiB) is safely bounded before diagnostic extraction
    let large_error_text = "E".repeat(100 * 1024);
    let (server_url_err, handle_err) = spawn_mock_server(move |_line, _headers, _body| {
        (500, vec![("Content-Type", "text/plain")], large_error_text)
    });
    let client_err = AdultHubClient::new(&server_url_err).expect("init client");
    let res_err = client_err.get_artwork_bytes("/api/v1/artwork/video/v1/poster");
    handle_err.join().unwrap();
    match res_err {
        Err(AdultHubError::Api {
            status, message, ..
        }) => {
            assert_eq!(status, 500);
            assert_eq!(message.len(), 250);
            assert!(message.starts_with("EEE"));
        }
        other => panic!("expected Api error with bounded message, got {other:?}"),
    }

    // Body I/O failure on success response is mapped to AdultHubError::Io (not InvalidUrl)
    let listener_ok = std::net::TcpListener::bind("127.0.0.1:0").expect("bind tcp");
    let port_ok = listener_ok.local_addr().unwrap().port();
    let handle_abort_ok = std::thread::spawn(move || {
        let (mut stream, _) = listener_ok.accept().expect("accept tcp");
        let mut buf = [0u8; 1024];
        let _ = std::io::Read::read(&mut stream, &mut buf);
        let partial = "HTTP/1.1 200 OK\r\nContent-Length: 5000\r\nConnection: close\r\n\r\npart";
        let _ = std::io::Write::write_all(&mut stream, partial.as_bytes());
        let _ = std::io::Write::flush(&mut stream);
        drop(stream);
    });
    let client_abort_ok =
        AdultHubClient::new(&format!("http://127.0.0.1:{port_ok}")).expect("init client");
    let res_abort_ok = client_abort_ok.get_artwork_bytes("/api/v1/artwork/video/v1/poster");
    handle_abort_ok.join().unwrap();
    match res_abort_ok {
        Err(AdultHubError::Io(_)) => {}
        other => panic!("expected AdultHubError::Io, got {other:?}"),
    }

    // Body I/O failure on error response is mapped to AdultHubError::Io (not InvalidUrl)
    let listener_err = std::net::TcpListener::bind("127.0.0.1:0").expect("bind tcp");
    let port_err = listener_err.local_addr().unwrap().port();
    let handle_abort_err = std::thread::spawn(move || {
        let (mut stream, _) = listener_err.accept().expect("accept tcp");
        let mut buf = [0u8; 1024];
        let _ = std::io::Read::read(&mut stream, &mut buf);
        let partial = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5000\r\nConnection: close\r\n\r\npart";
        let _ = std::io::Write::write_all(&mut stream, partial.as_bytes());
        let _ = std::io::Write::flush(&mut stream);
        drop(stream);
    });
    let client_abort_err =
        AdultHubClient::new(&format!("http://127.0.0.1:{port_err}")).expect("init client");
    let res_abort_err = client_abort_err.get_artwork_bytes("/api/v1/artwork/video/v1/poster");
    handle_abort_err.join().unwrap();
    match res_abort_err {
        Err(AdultHubError::Io(_)) => {}
        other => panic!("expected AdultHubError::Io, got {other:?}"),
    }
}
