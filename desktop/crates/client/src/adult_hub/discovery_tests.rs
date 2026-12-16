//! Discovery, extended catalog filters and optional-field tolerance.
//!
//! These wire tests pin the 0.8.0 contract (`/catalog/discover`, seeded
//! `sort=random`, the `reasons` explanation) and the behaviour of an older
//! server that answers 404 or silently ignores the new query parameters.

use super::test_support::*;
use super::*;

const DISCOVER_BODY: &str = r#"{
    "seed": "2026121610-abc123",
    "sections": [
        {
            "id": "continue_watching",
            "kind": "continue_watching",
            "title": "Continue watching",
            "more_params": {"sort": "last_watched", "direction": "desc"},
            "items": [
                {
                    "id": "telegram:100:1",
                    "title": "Half watched",
                    "duration_seconds": 900,
                    "user_state": {"played_percentage": 42.0, "position_seconds": 380}
                }
            ]
        },
        {
            "id": "discover_new",
            "kind": "discover_new",
            "title": "Discover something new",
            "more_params": {
                "sort": "random",
                "unwatched_only": true,
                "seed": "2026121610-abc123:discover",
                "in_progress_only": false,
                "brand_new_key": "ignored"
            },
            "items": [
                {"id": "telegram:100:2", "title": "Fresh", "duration_seconds": 600}
            ]
        },
        {
            "id": "empty_row",
            "kind": "some_future_kind",
            "title": "A row this client has never heard of",
            "items": []
        }
    ]
}"#;

#[test]
fn discover_request_and_response_follow_the_080_contract() {
    let (server_url, handle) = spawn_mock_server(|line, headers, _body| {
        assert_eq!(
            line,
            "GET /api/v1/catalog/discover?limit_per_section=16&refresh=true HTTP/1.1"
        );
        assert!(headers.contains("authorization: Bearer discovery_token"));
        (
            200,
            vec![("Content-Type", "application/json")],
            DISCOVER_BODY.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url)
        .expect("init")
        .with_token("discovery_token");
    let response = client
        .get_catalog_discover(16, None, true)
        .expect("discover");
    handle.join().unwrap();

    assert_eq!(response.seed.as_deref(), Some("2026121610-abc123"));
    // A row without items is not a section a client can render.
    assert_eq!(response.visible_sections().count(), 2);
    assert!(response.section("SOME_FUTURE_KIND").is_some());

    let continue_watching = response.section("continue_watching").expect("row");
    assert_eq!(continue_watching.title, "Continue watching");
    assert_eq!(
        continue_watching.more_params.sort.as_deref(),
        Some("last_watched")
    );
    assert_eq!(
        continue_watching.more_params.direction.as_deref(),
        Some("desc")
    );
    // The internal flag is read, never invented: the full list does not support it.
    assert_eq!(continue_watching.more_params.in_progress_only, None);
    let state = continue_watching.items[0]
        .user_state
        .as_ref()
        .expect("user state");
    assert_eq!(state.played_percentage, Some(42.0));

    let discover = response.section("discover_new").expect("row");
    assert_eq!(discover.more_params.unwatched_only, Some(true));
    assert_eq!(discover.more_params.in_progress_only, Some(false));
    assert_eq!(
        discover.more_params.seed.as_deref(),
        Some("2026121610-abc123:discover")
    );
}

#[test]
fn discover_seed_continues_a_sequence_without_refresh() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert_eq!(
            line,
            "GET /api/v1/catalog/discover?limit_per_section=8&seed=abc123 HTTP/1.1"
        );
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"seed": "abc123", "sections": []}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let response = client
        .get_catalog_discover(8, Some("  abc123  "), false)
        .expect("discover");
    handle.join().unwrap();
    assert_eq!(response.seed.as_deref(), Some("abc123"));
    assert_eq!(response.sections.len(), 0);
}

#[test]
fn discover_limit_is_clamped_to_the_documented_range() {
    // 2 is below the server's minimum of 4: sending it would be a 400 the user
    // cannot fix, so the client clamps instead.
    for (requested, expected) in [(2u8, 4u8), (24, 24), (40, 24)] {
        let (server_url, handle) = spawn_mock_server(move |line, _headers, _body| {
            assert!(
                line.contains(&format!("limit_per_section={expected}")),
                "unexpected line: {line}"
            );
            (
                200,
                vec![("Content-Type", "application/json")],
                r#"{"sections": []}"#.to_string(),
            )
        });
        let client = AdultHubClient::new(&server_url).expect("init");
        client
            .get_catalog_discover(requested, None, false)
            .expect("discover");
        handle.join().unwrap();
    }
}

/// The request line's target (`/path?query`), so a mock can answer with a
/// redirect derived from what the client actually asked for.
fn request_target(line: &str) -> String {
    line.split_whitespace()
        .nth(1)
        .expect("request target")
        .to_string()
}

/// Host header of the mock request, so an absolute `Location` can point at the
/// same origin without hard-coding the ephemeral port.
fn request_host(headers: &str) -> String {
    headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("host")
                .then(|| value.trim().to_string())
        })
        .expect("mock request host")
}

/// Runs one `discover` request against a mock that answers `status` and, when
/// given, a `Location` header built from this template.
///
/// Placeholders: `{path_only}` is what the client asked for without its query,
/// `{path}` is that target including the query, `{host}` is the mock's
/// `host:port` and `{hostname}` its host without the port.
fn discover_with_redirect(status: u16, location: Option<&'static str>) -> AdultHubError {
    let (server_url, handle) = spawn_mock_server(move |line, headers, _body| {
        let host = request_host(headers);
        let hostname = host.split(':').next().unwrap_or(&host).to_string();
        let target = request_target(line);
        let path_only = target.split('?').next().unwrap_or(&target).to_string();
        let location_headers = match location {
            Some(template) => {
                // `{path_only}` first: `{path}` is a prefix of it.
                let resolved = template
                    .replace("{path_only}", &path_only)
                    .replace("{path}", &target)
                    .replace("{host}", &host)
                    .replace("{hostname}", &hostname);
                let leaked: &'static str = String::leak(resolved);
                vec![("Location", leaked)]
            }
            None => Vec::new(),
        };
        (status, location_headers, String::new())
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let err = client
        .get_catalog_discover(16, None, true)
        .expect_err("a redirect is not a discovery payload");
    handle.join().unwrap();
    err
}

#[test]
fn the_confirmed_legacy_redirect_is_the_only_redirect_read_as_a_missing_feature() {
    // The exact 0.7.8 answer for /api/v1/catalog/discover: 307 to the same
    // origin's admin path, query preserved. This is the one shape that means
    // "this server has no discovery".
    for (status, location) in [
        (307u16, "/admin{path}"),
        (308, "/admin{path}"),
        (307, "http://{host}/admin{path}"),
    ] {
        let err = discover_with_redirect(status, Some(location));
        assert!(
            err.is_endpoint_unavailable(),
            "{status} to {location} must read as a missing feature: {err}"
        );
        assert!(!err.is_not_found(), "the status itself is a redirect");
        assert!(!err.is_unauthorized());
        assert!(!err.is_retryable(), "a redirect must not be retried");
    }
}

#[test]
fn every_other_redirect_stays_a_visible_failure() {
    // A redirect that is not the verified legacy shape must never disable a
    // feature for the session: it is a server or proxy problem the user has to
    // see, not an old server.
    for (status, location) in [
        // Authentication wall behind a reverse proxy.
        (307u16, Some("/login?next=/")),
        // Same origin and right prefix, but the query was dropped.
        (307, Some("/admin{path_only}")),
        // A different path, even with the admin prefix.
        (
            307,
            Some("/admin/api/v1/catalog/videos?limit_per_section=16"),
        ),
        // Another host.
        (307, Some("https://other.example/admin{path}")),
        // Same origin string but a different scheme.
        (307, Some("https://{host}/admin{path}")),
        // The same host on another port is another origin.
        (307, Some("http://{hostname}:9/admin{path}")),
        // Only 307 and 308 are the confirmed variants.
        (301, Some("/admin{path}")),
        (302, Some("/admin{path}")),
        // No target at all.
        (307, None),
        // Not modified: 304 is not a redirect and carries no target.
        (304, None),
    ] {
        let err = discover_with_redirect(status, location);
        assert!(
            !err.is_endpoint_unavailable(),
            "{status} to {location:?} must stay a failure, not a missing feature: {err}"
        );
        assert!(!err.is_unauthorized(), "{status} to {location:?}");
    }
}

#[test]
fn a_resolved_legacy_redirect_never_leaks_the_origin_into_the_error() {
    let err = discover_with_redirect(307, Some("http://{host}/admin{path}"));
    match err {
        AdultHubError::LegacyAdminRedirect { status, location } => {
            assert_eq!(status, 307);
            // Path and query only: no scheme, no host, no port, no credentials.
            assert!(
                location.starts_with("/admin/api/v1/catalog/discover?"),
                "{location}"
            );
            assert!(!location.contains("127.0.0.1"), "{location}");
            assert!(!location.contains("http"), "{location}");
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn an_older_server_without_discover_is_reported_as_missing_not_as_a_failure() {
    let (server_url, handle) = spawn_mock_server(|_line, _headers, _body| {
        (
            404,
            vec![("Content-Type", "application/json")],
            r#"{"detail": "Not Found"}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let err = client
        .get_catalog_discover(16, None, true)
        .expect_err("404 has no discovery");
    handle.join().unwrap();
    assert!(err.is_not_found());
    assert!(!err.is_unauthorized());
}

#[test]
fn authentication_and_server_failures_are_never_mistaken_for_a_missing_feature() {
    for (status, body, check) in [
        (
            401u16,
            r#"{"detail": "token expired"}"#,
            (|err: &AdultHubError| err.is_unauthorized()) as fn(&AdultHubError) -> bool,
        ),
        (
            403,
            r#"{"detail": "forbidden"}"#,
            (|err: &AdultHubError| err.is_unauthorized()) as fn(&AdultHubError) -> bool,
        ),
        (
            400,
            r#"{"detail": "invalid seed"}"#,
            |err: &AdultHubError| matches!(err, AdultHubError::Api { status: 400, .. }),
        ),
        (500, r#"{"detail": "boom"}"#, |err: &AdultHubError| {
            matches!(err, AdultHubError::Api { status: 500, .. })
        }),
        (
            503,
            r#"{"detail": "unavailable"}"#,
            |err: &AdultHubError| matches!(err, AdultHubError::Api { status: 503, .. }),
        ),
    ] {
        // A retryable status is retried, so the mock must answer every attempt.
        let attempts = if status >= 500 { 3 } else { 1 };
        let (server_url, handle) =
            spawn_mock_server_n(attempts, move |_attempt, _line, _headers, _body| {
                (
                    status,
                    vec![("Content-Type", "application/json")],
                    body.to_string(),
                )
            });
        let client = AdultHubClient::new(&server_url).expect("init");
        let err = client
            .get_catalog_discover(16, None, true)
            .expect_err("no discovery payload");
        handle.join().unwrap();
        assert!(check(&err), "unexpected error for HTTP {status}: {err}");
        assert!(
            !err.is_not_found(),
            "HTTP {status} must not be downgraded to an unsupported feature"
        );
        // Only a missing endpoint is downgraded. An authentication, validation
        // or server failure must stay visible to the user as a failure.
        assert!(
            !err.is_endpoint_unavailable(),
            "HTTP {status} must stay a visible failure, not 'unsupported'"
        );
    }
}

#[test]
fn a_network_failure_is_never_reported_as_a_missing_feature() {
    // Reserve a port, then close it: connecting to it fails immediately, which
    // is what a server that is down looks like to the client.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve a port");
        listener.local_addr().expect("local addr").port()
    };
    let client = AdultHubClient::new(&format!("http://127.0.0.1:{port}")).expect("init");
    let err = client
        .get_catalog_discover(16, None, true)
        .expect_err("nothing is listening");

    assert!(
        matches!(err, AdultHubError::Http(_)),
        "expected a transport error, got: {err}"
    );
    assert!(!err.is_endpoint_unavailable());
    assert!(!err.is_not_found());
    assert!(!err.is_unauthorized());
}

#[test]
fn an_older_server_that_ignores_the_seed_returns_no_sequence_seed() {
    // 0.7.x answers 200 for the same request but has no seeded shuffle: the
    // reply carries neither `seed` nor stable paging. Reading it as "seeded"
    // would page a sequence the server never promised.
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.contains("sort=random"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [{"id": "v1", "title": "A", "duration_seconds": 10}],
                "total_count": 1, "offset": 0, "limit": 50, "has_more": false}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let page = client
        .get_catalog_videos(&CatalogVideosQuery {
            sort: Some("random"),
            refresh: true,
            ..Default::default()
        })
        .expect("random page");
    handle.join().unwrap();

    assert_eq!(page.sequence_seed(), None);
    assert!(!page.has_more);
    assert_eq!(page.items.len(), 1);
}

#[test]
fn a_seeded_random_page_exposes_the_seed_for_the_next_page() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.contains("sort=random"));
        assert!(line.contains("refresh=true"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 120, "offset": 0, "limit": 50,
                "has_more": true, "seed": "  a1b2c3  "}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let page = client
        .get_catalog_videos(&CatalogVideosQuery {
            sort: Some("random"),
            refresh: true,
            ..Default::default()
        })
        .expect("random page");
    handle.join().unwrap();

    assert_eq!(page.sequence_seed(), Some("a1b2c3"));
    assert!(page.has_more);
}

#[test]
fn extended_filters_are_encoded_only_when_selected() {
    let expected = concat!(
        "GET /api/v1/catalog/videos?offset=0&limit=50&sort=random",
        "&unwatched_only=true&year=2024&min_height=1080&recent_days=30",
        "&seed=abc&refresh=true HTTP/1.1"
    );
    let (server_url, handle) = spawn_mock_server(move |line, _headers, _body| {
        assert_eq!(line, expected);
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 50, "has_more": false}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    client
        .get_catalog_videos(&CatalogVideosQuery {
            offset: Some(0),
            limit: Some(50),
            sort: Some("random"),
            unwatched_only: Some(true),
            year: Some(2024),
            min_height: Some(1080),
            recent_days: Some(30),
            seed: Some("abc"),
            refresh: true,
            ..Default::default()
        })
        .expect("filtered page");
    handle.join().unwrap();
}

#[test]
fn watched_and_unwatched_are_separate_parameters() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.contains("watched_only=true"));
        assert!(!line.contains("unwatched_only"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 50, "has_more": false}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let query = CatalogVideosQuery {
        watched_only: Some(true),
        ..Default::default()
    };
    assert!(query.uses_extended_filters());
    client.get_catalog_videos(&query).expect("watched page");
    handle.join().unwrap();
}

#[test]
fn a_seed_longer_than_the_server_limit_is_truncated_not_rejected() {
    let long_seed = "s".repeat(90);
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.contains(&format!("seed={}", "s".repeat(64))));
        assert!(!line.contains(&"s".repeat(65)));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [], "total_count": 0, "offset": 0, "limit": 50, "has_more": false}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    client
        .get_catalog_videos(&CatalogVideosQuery {
            sort: Some("random"),
            seed: Some(&long_seed),
            ..Default::default()
        })
        .expect("paged");
    handle.join().unwrap();
}

#[test]
fn similar_items_expose_their_optional_reason_and_tolerate_its_absence() {
    let (server_url, handle) = spawn_mock_server(|line, _headers, _body| {
        assert!(line.contains("/api/v1/catalog/videos/telegram%3A1%3A2/similar?limit=8"));
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [
                {"id": "a", "title": "Explained", "duration_seconds": 60,
                 "reasons": ["Same studio", " Shared performer "]},
                {"id": "b", "title": "Unexplained", "duration_seconds": 60},
                {"id": "c", "title": "Explicitly empty", "duration_seconds": 60,
                 "reasons": null}
            ]}"#
            .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let response = client
        .get_similar_videos("telegram:1:2", 8)
        .expect("similar");
    handle.join().unwrap();

    assert_eq!(response.items.len(), 3);
    assert_eq!(response.items[0].primary_reason(), Some("Same studio"));
    assert_eq!(response.items[1].primary_reason(), None);
    assert_eq!(response.items[2].reasons, Vec::<String>::new());
}

#[test]
fn a_card_without_title_or_length_does_not_drop_the_page() {
    let (server_url, handle) = spawn_mock_server(|_line, _headers, _body| {
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [
                {"id": "bare", "poster_url": null, "plot": null},
                {"id": "full", "title": "Titled", "duration_seconds": 120}
            ], "total_count": 2, "offset": 0, "limit": 50, "has_more": false}"#
                .to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let page = client
        .get_catalog_videos(&CatalogVideosQuery::default())
        .expect("page with a metadata-poor card");
    handle.join().unwrap();

    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].title, "");
    assert_eq!(page.items[0].duration_seconds, 0);
    assert!(page.items[0].reasons.is_empty());
    assert_eq!(page.items[1].title, "Titled");
}

#[test]
fn a_malformed_page_is_still_a_contract_error() {
    // Tolerance for missing optional fields must not hide a broken payload.
    let (server_url, handle) = spawn_mock_server(|_line, _headers, _body| {
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"items": [{"title": "no id"}]}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init");
    let err = client
        .get_catalog_videos(&CatalogVideosQuery::default())
        .expect_err("id is required");
    handle.join().unwrap();
    assert!(matches!(err, AdultHubError::Serialization(_)));
}
