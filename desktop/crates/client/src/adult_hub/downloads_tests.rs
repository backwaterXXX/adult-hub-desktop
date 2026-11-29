//! Range resume evaluation, download streams and part-file metadata.

use super::*;

#[test]
fn test_evaluate_range_resume_matching_206() {
    let outcome = evaluate_range_resume(
        206,
        Some("bytes 1048576-2097151/2097152"),
        Some(1048576),
        1048576,
        Some(2097152),
    );
    assert_eq!(
        outcome,
        RangeResumeOutcome::Resume {
            start_byte: 1048576,
            total_bytes: Some(2097152),
        }
    );

    // Resuming without prior known total succeeds and records server total
    let outcome2 = evaluate_range_resume(206, Some("bytes 500-999/1000"), Some(500), 500, None);
    assert_eq!(
        outcome2,
        RangeResumeOutcome::Resume {
            start_byte: 500,
            total_bytes: Some(1000),
        }
    );
}

#[test]
fn test_evaluate_range_resume_mismatched_start_offset() {
    // Server returned range starting at 0 when client asked from 500
    let outcome = evaluate_range_resume(206, Some("bytes 0-999/1000"), Some(1000), 500, Some(1000));
    assert!(matches!(
        outcome,
        RangeResumeOutcome::Restart { ref reason, total_bytes: Some(1000) }
            if reason.contains("does not match local existing bytes")
    ));

    // Server returned range starting at 200 when client had 500
    let outcome2 =
        evaluate_range_resume(206, Some("bytes 200-999/1000"), Some(800), 500, Some(1000));
    assert!(matches!(
        outcome2,
        RangeResumeOutcome::Restart { ref reason, .. }
            if reason.contains("does not match local existing bytes")
    ));
}

#[test]
fn test_evaluate_range_resume_mismatched_total_file_size() {
    // Server file size changed from 1000 to 2000 (different encoding or media source)
    let outcome = evaluate_range_resume(
        206,
        Some("bytes 500-1999/2000"),
        Some(1500),
        500,
        Some(1000),
    );
    assert!(matches!(
        outcome,
        RangeResumeOutcome::Restart { ref reason, total_bytes: Some(2000) }
            if reason.contains("file size changed from 1000 to 2000")
    ));
}

#[test]
fn test_evaluate_range_resume_http_200_with_existing_bytes() {
    // Server returned full file (HTTP 200) ignoring Range request
    let outcome = evaluate_range_resume(200, None, Some(5000), 1000, Some(5000));
    assert!(matches!(
        outcome,
        RangeResumeOutcome::Restart { ref reason, total_bytes: Some(5000) }
            if reason.contains("ignoring Range request")
    ));

    // Starting from byte 0 with 200 OK is a normal clean download
    let outcome2 = evaluate_range_resume(200, None, Some(5000), 0, Some(5000));
    assert_eq!(
        outcome2,
        RangeResumeOutcome::Resume {
            start_byte: 0,
            total_bytes: Some(5000),
        }
    );
}

#[test]
fn test_evaluate_range_resume_http_416() {
    // Partial bytes on disk out of bounds -> Restart cleanly
    let outcome = evaluate_range_resume(416, Some("bytes */1000"), None, 1200, Some(1000));
    assert!(matches!(
        outcome,
        RangeResumeOutcome::Restart { ref reason, .. }
            if reason.contains("local partial bytes out of bounds")
    ));

    // If existing bytes is 0 and 416 occurs -> Fatal error
    let outcome2 = evaluate_range_resume(416, Some("bytes */0"), None, 0, None);
    assert!(matches!(
        outcome2,
        RangeResumeOutcome::Error { status: 416, .. }
    ));
}

#[test]
fn test_evaluate_range_resume_http_401_and_errors() {
    let outcome_401 = evaluate_range_resume(401, None, None, 500, Some(1000));
    assert!(matches!(
        outcome_401,
        RangeResumeOutcome::Error { status: 401, ref message }
            if message.contains("Session expired")
    ));

    let outcome_502 = evaluate_range_resume(502, None, None, 500, Some(1000));
    assert!(matches!(
        outcome_502,
        RangeResumeOutcome::Error { status: 502, .. }
    ));
}

#[test]
fn test_wire_download_stream_with_bearer_auth_scoping() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let address = listener.local_addr().expect("local addr");
    let server_url = format!("http://{address}");

    let handle = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("accept");
        let mut req_buf = [0u8; 2048];
        let n = socket.read(&mut req_buf).expect("read");
        let req_str = String::from_utf8_lossy(&req_buf[..n]);

        // Verify requested URL and headers:
        assert!(req_str.starts_with("GET /api/v1/playback/stream/canonical_123 HTTP/1.1"));
        // Bearer token strictly in Authorization header:
        assert!(
            req_str.contains("authorization: Bearer ah_tok_download_test\r\n")
                || req_str.contains("Authorization: Bearer ah_tok_download_test\r\n")
        );
        // Range header present:
        assert!(
            req_str.contains("range: bytes=100-\r\n") || req_str.contains("Range: bytes=100-\r\n")
        );
        // Bearer token NEVER in URL path or query string:
        assert!(
            !req_str
                .lines()
                .next()
                .unwrap()
                .contains("ah_tok_download_test")
        );

        let body = b"streamdata12345";
        let resp = format!(
            "HTTP/1.1 206 Partial Content\r\n\
                 Content-Type: application/octet-stream\r\n\
                 Accept-Ranges: bytes\r\n\
                 Content-Range: bytes 100-114/200\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: private, no-store\r\n\
                 \r\n",
            body.len()
        );
        socket.write_all(resp.as_bytes()).expect("write");
        socket.write_all(body).expect("write body");
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("ah_tok_download_test");

    let stream_url = client
        .resolve_stream_url("/api/v1/playback/stream/canonical_123")
        .expect("resolve stream URL");
    assert_eq!(
        stream_url,
        format!("{server_url}/api/v1/playback/stream/canonical_123")
    );

    let req_builder = client
        .build_stream_request(&stream_url, Some("bytes=100-"))
        .expect("build request");
    let mut resp = req_builder.send().expect("send request");
    assert_eq!(resp.status().as_u16(), 206);
    let mut buf = Vec::new();
    resp.read_to_end(&mut buf).expect("read body");
    assert_eq!(buf, b"streamdata12345");

    handle.join().unwrap();
}

#[test]
fn test_wire_download_token_renewal_flow() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let address = listener.local_addr().expect("local addr");
    let server_url = format!("http://{address}");

    let handle = std::thread::spawn(move || {
        // Request 1: GET stream with expired token -> returns 401
        {
            let (mut socket, _) = listener.accept().expect("accept 1");
            let mut buf = [0u8; 2048];
            let n = socket.read(&mut buf).expect("read 1");
            let req_str = String::from_utf8_lossy(&buf[..n]);
            assert!(req_str.contains("Bearer ah_tok_expired"));

            let resp = "HTTP/1.1 401 Unauthorized\r\n\
                            Content-Type: application/problem+json\r\n\
                            Cache-Control: private, no-store\r\n\
                            Content-Length: 35\r\n\
                            \r\n\
                            {\"error\":\"Session token is expired\"}";
            socket.write_all(resp.as_bytes()).expect("write 401");
        }

        // Request 2: POST /api/v1/auth/refresh -> returns fresh tokens
        {
            let (mut socket, _) = listener.accept().expect("accept 2");
            let mut buf = [0u8; 2048];
            let n = socket.read(&mut buf).expect("read 2");
            let req_str = String::from_utf8_lossy(&buf[..n]);
            assert!(req_str.starts_with("POST /api/v1/auth/refresh HTTP/1.1"));
            assert!(req_str.contains("\"refresh_token\":\"ah_ref_valid_rotate\""));

            let refresh_body = r#"{"access_token":"ah_tok_renewed_456","token_type":"Bearer","expires_in":900,"refresh_token":"ah_ref_rotated_789"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\n\
                     Content-Type: application/json\r\n\
                     Cache-Control: private, no-store\r\n\
                     Content-Length: {}\r\n\
                     \r\n\
                     {}",
                refresh_body.len(),
                refresh_body
            );
            socket.write_all(resp.as_bytes()).expect("write refresh");
        }

        // Request 3: GET stream retried with renewed token -> returns 206 Partial Content
        {
            let (mut socket, _) = listener.accept().expect("accept 3");
            let mut buf = [0u8; 2048];
            let n = socket.read(&mut buf).expect("read 3");
            let req_str = String::from_utf8_lossy(&buf[..n]);
            assert!(req_str.contains("Bearer ah_tok_renewed_456"));
            assert!(!req_str.contains("ah_tok_expired"));
            assert!(req_str.contains("bytes=256-"));

            let body = b"renewed_stream_payload";
            let resp = format!(
                "HTTP/1.1 206 Partial Content\r\n\
                     Content-Type: application/octet-stream\r\n\
                     Accept-Ranges: bytes\r\n\
                     Content-Range: bytes 256-277/500\r\n\
                     Content-Length: {}\r\n\
                     Cache-Control: private, no-store\r\n\
                     \r\n",
                body.len()
            );
            socket.write_all(resp.as_bytes()).expect("write stream");
            socket.write_all(body).expect("write body");
        }
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init client")
        .with_token("ah_tok_expired");

    // Attempt 1 fails with 401
    let req1 = client
        .build_stream_request("/api/v1/playback/stream/item1", Some("bytes=256-"))
        .unwrap();
    let res1 = req1.send().expect("send initial");
    assert_eq!(res1.status().as_u16(), 401);

    // Client detects 401 and calls refresh_token
    let refreshed = client
        .refresh_token("ah_ref_valid_rotate")
        .expect("refresh token");
    assert_eq!(refreshed.access_token, "ah_tok_renewed_456");
    assert_eq!(refreshed.refresh_token, "ah_ref_rotated_789");
    assert_eq!(client.token().as_deref(), Some("ah_tok_renewed_456"));

    // Attempt 2 succeeds with renewed Bearer token
    let req2 = client
        .build_stream_request("/api/v1/playback/stream/item1", Some("bytes=256-"))
        .unwrap();
    let mut res2 = req2.send().expect("send retried");
    assert_eq!(res2.status().as_u16(), 206);
    let mut data = Vec::new();
    res2.read_to_end(&mut data).expect("read data");
    assert_eq!(data, b"renewed_stream_payload");

    handle.join().unwrap();
}

#[test]
fn test_part_file_metadata_lifecycle_and_matching() {
    let temp_dir = std::env::temp_dir().join(format!("ah-meta-test-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&temp_dir);
    let part_file = temp_dir.join("test_video.mp4.part");

    // Before creation, sidecar does not exist
    assert!(PartFileMetadata::read_from_sidecar(&part_file).is_none());

    let meta = PartFileMetadata::new(
        "vid_42",
        Some("720p".to_string()),
        "adulthub:http://127.0.0.1:8090|vid_42|720p|/stream/720",
        Some(50_000_000),
    );

    // Matching checks
    assert!(meta.matches(
        "vid_42",
        Some("720p"),
        "adulthub:http://127.0.0.1:8090|vid_42|720p|/stream/720"
    ));
    // Rendition mismatch:
    assert!(!meta.matches(
        "vid_42",
        Some("1080p"),
        "adulthub:http://127.0.0.1:8090|vid_42|720p|/stream/720"
    ));
    assert!(!meta.matches(
        "vid_42",
        None,
        "adulthub:http://127.0.0.1:8090|vid_42|720p|/stream/720"
    ));
    // Item ID mismatch:
    assert!(!meta.matches(
        "vid_99",
        Some("720p"),
        "adulthub:http://127.0.0.1:8090|vid_42|720p|/stream/720"
    ));
    // Source identity mismatch:
    assert!(!meta.matches(
        "vid_42",
        Some("720p"),
        "adulthub:http://127.0.0.1:8090|vid_42|720p|/stream/different"
    ));

    // Persistence to sidecar
    meta.save_to_sidecar(&part_file).expect("save sidecar");
    let loaded = PartFileMetadata::read_from_sidecar(&part_file).expect("read sidecar");
    assert_eq!(loaded, meta);

    // Removal
    PartFileMetadata::remove_sidecar(&part_file);
    assert!(PartFileMetadata::read_from_sidecar(&part_file).is_none());

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_part_file_metadata_optional_unknown_expected_bytes() {
    let meta = PartFileMetadata::new(
        "vid_42",
        None,
        "adulthub:http://127.0.0.1:8090|vid_42|default|/stream",
        None,
    );
    let json = serde_json::to_string(&meta).expect("serialize");
    let deserialized: PartFileMetadata = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(deserialized.expected_total_bytes, None);
    assert!(deserialized.matches(
        "vid_42",
        None,
        "adulthub:http://127.0.0.1:8090|vid_42|default|/stream"
    ));
}
