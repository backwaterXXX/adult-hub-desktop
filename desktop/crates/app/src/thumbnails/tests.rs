//! Tests for the artwork cache, resolver scope and the decode pipeline.

use super::{
    cache_url_variants, decode_dynamic_image, is_non_image_content_type,
    is_resolver_origin_request, resolve_resolver_thumbnail_url_at, retryable_image_status,
};
use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

static RESOLVER_REQUEST_TEST_LOCK: Mutex<()> = Mutex::new(());

fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 1024];
    while let Ok(count) = stream.read(&mut buffer) {
        if count == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..count]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

fn respond(stream: &mut TcpStream, response: &[u8]) {
    stream.write_all(response).unwrap();
    stream.flush().unwrap();
}

#[test]
fn resolves_absolute_resolver_admin_urls_to_configured_origin() {
    let resolved = resolve_resolver_thumbnail_url_at(
        "https://old.example/admin/api/v2/video-phash/thumbnail?video_id=telegram%3Ac%3A1",
        "https://resolver.example/prefix",
    );
    assert_eq!(
        resolved.as_deref(),
        Some(
            "https://resolver.example/prefix/admin/api/v2/video-phash/thumbnail?video_id=telegram%3Ac%3A1"
        )
    );

    let resolved_trailing = resolve_resolver_thumbnail_url_at(
        "https://old.example/admin/api/v2/video-phash/thumbnail?video_id=telegram%3Ac%3A1",
        "https://resolver.example/prefix/",
    );
    assert_eq!(
        resolved_trailing.as_deref(),
        Some(
            "https://resolver.example/prefix/admin/api/v2/video-phash/thumbnail?video_id=telegram%3Ac%3A1"
        )
    );

    let resolved_no_prefix = resolve_resolver_thumbnail_url_at(
        "https://old.example/admin/api/v2/video-phash/thumbnail?video_id=telegram%3Ac%3A1",
        "https://resolver.example",
    );
    assert_eq!(
        resolved_no_prefix.as_deref(),
        Some(
            "https://resolver.example/admin/api/v2/video-phash/thumbnail?video_id=telegram%3Ac%3A1"
        )
    );

    let resolved_api = resolve_resolver_thumbnail_url_at(
        "https://old.example/api/v1/artwork/video/telegram%3Ac%3A1/poster",
        "https://resolver.example/prefix",
    );
    assert_eq!(
        resolved_api.as_deref(),
        Some("https://resolver.example/prefix/api/v1/artwork/video/telegram%3Ac%3A1/poster")
    );

    let resolved_rel_api = resolve_resolver_thumbnail_url_at(
        "/api/v1/artwork/performer/stashdb%3Auuid-123/photo",
        "https://resolver.example/prefix",
    );
    assert_eq!(
        resolved_rel_api.as_deref(),
        Some("https://resolver.example/prefix/api/v1/artwork/performer/stashdb%3Auuid-123/photo")
    );
}

#[test]
fn joins_relative_image_paths_without_losing_base_prefix_or_query_encoding() {
    let resolved = resolve_resolver_thumbnail_url_at(
        "images/poster%20one.jpg?size=small&tag=a%2Bb",
        "https://resolver.example/prefix/",
    );
    assert_eq!(
        resolved.as_deref(),
        Some("https://resolver.example/prefix/images/poster%20one.jpg?size=small&tag=a%2Bb")
    );
}

#[test]
fn leaves_external_https_cdn_urls_on_their_origin() {
    let resolved = resolve_resolver_thumbnail_url_at(
        "https://cdn.example/poster.jpg",
        "https://resolver.example",
    );
    assert_eq!(resolved.as_deref(), Some("https://cdn.example/poster.jpg"));

    // External CDN URL remains usable even when resolver base is empty or invalid
    assert_eq!(
        resolve_resolver_thumbnail_url_at("https://cdn.example/poster.jpg", "").as_deref(),
        Some("https://cdn.example/poster.jpg")
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at("https://cdn.example/poster.jpg", "invalid-scheme://")
            .as_deref(),
        Some("https://cdn.example/poster.jpg")
    );

    // External /api/... URLs untouched (not narrowed /api/v1/artwork/ rewrite routes)
    assert_eq!(
        resolve_resolver_thumbnail_url_at(
            "https://cdn.example/api/v2/items/poster.jpg",
            "https://resolver.example"
        )
        .as_deref(),
        Some("https://cdn.example/api/v2/items/poster.jpg")
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at("https://cdn.example/api/v2/items/poster.jpg", "")
            .as_deref(),
        Some("https://cdn.example/api/v2/items/poster.jpg")
    );

    // Resolver local routes require valid resolver base; rejected when base is empty
    assert_eq!(
        resolve_resolver_thumbnail_url_at("https://old.example/api/v1/artwork/video/v1/poster", ""),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at(
            "https://old.example/admin/api/v2/video-phash/thumbnail?id=1",
            ""
        ),
        None
    );
}

#[test]
fn rejects_non_http_image_schemes() {
    assert_eq!(
        resolve_resolver_thumbnail_url_at("file:///tmp/poster.jpg", "https://resolver.example"),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at("file:///tmp/poster.jpg", ""),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at(
            "ftp://cdn.example/poster.jpg",
            "https://resolver.example"
        ),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at("javascript:alert(1)", "https://resolver.example"),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at("data:image/png;base64,123", ""),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at(
            "https://user:secret@cdn.example/poster.jpg",
            "https://resolver.example"
        ),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at("https://user:secret@cdn.example/poster.jpg", ""),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at(
            "https://user@cdn.example/poster.jpg",
            "https://resolver.example"
        ),
        None
    );
    assert_eq!(
        resolve_resolver_thumbnail_url_at(
            "https://:secret@cdn.example/poster.jpg",
            "https://resolver.example"
        ),
        None
    );
}

#[test]
fn resolver_token_is_scoped_to_its_origin_and_not_redirected_hosts() {
    let original =
        url::Url::parse("https://resolver.example/admin/api/v2/video-phash/thumbnail?id=anon")
            .unwrap();
    let same_origin = url::Url::parse("https://resolver.example/cdn/image.jpg").unwrap();
    let redirected = url::Url::parse("https://cdn.example/image.jpg").unwrap();

    assert!(is_resolver_origin_request(
        &original,
        &original,
        "https://resolver.example/base"
    ));
    assert!(is_resolver_origin_request(
        &original,
        &same_origin,
        "https://resolver.example/base"
    ));
    assert!(!is_resolver_origin_request(
        &original,
        &redirected,
        "https://resolver.example/base"
    ));
    assert!(!is_resolver_origin_request(
        &redirected,
        &redirected,
        "https://resolver.example/base"
    ));
}

#[test]
fn resolver_thumbnail_request_sends_token_only_to_configured_origin() {
    let _guard = RESOLVER_REQUEST_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let resolver = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let resolver_address = resolver.local_addr().unwrap();
    let cdn = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let cdn_address = cdn.local_addr().unwrap();

    let cdn_server = std::thread::spawn(move || {
        let (mut stream, _) = cdn.accept().unwrap();
        let request = read_request(&mut stream);
        respond(
            &mut stream,
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        );
        request
    });
    let resolver_server = std::thread::spawn(move || {
        let (mut stream, _) = resolver.accept().unwrap();
        let request = read_request(&mut stream);
        let location = format!("http://{cdn_address}/thumbnail.jpg");
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        respond(&mut stream, response.as_bytes());
        request
    });

    super::set_resolver_base_url(&format!("http://{resolver_address}"));
    super::set_resolver_auth_token(Some("test-resolver-token"));
    let result = super::send_image_request(
        &format!("http://{resolver_address}/admin/api/v2/video-phash/thumbnail?id=anonymous"),
        None,
    );
    assert!(result.is_ok());
    assert!(result.unwrap().status().is_success());

    let resolver_request = resolver_server.join().unwrap().to_ascii_lowercase();
    let cdn_request = cdn_server.join().unwrap().to_ascii_lowercase();
    assert!(resolver_request.contains("x-emby-token: test-resolver-token"));
    assert!(!cdn_request.contains("x-emby-token:"));
    super::set_resolver_auth_token(None);
    super::set_resolver_base_url("");
}

#[test]
fn rejects_html_and_json_success_responses_as_invalid_image_responses() {
    assert!(is_non_image_content_type("text/html; charset=utf-8"));
    assert!(is_non_image_content_type("application/json"));
    assert!(is_non_image_content_type("application/problem+json"));
    assert!(is_non_image_content_type("application/xml"));
    assert!(!is_non_image_content_type("image/jpeg"));
    assert!(!is_non_image_content_type("application/octet-stream"));
    assert!(!is_non_image_content_type(""));
}

#[test]
fn diagnostic_subject_identifies_items_without_credentials() {
    assert_eq!(
        super::diagnostic_subject(
            "https://media.example/Items/6ba7b810-9dad-11d1-80b4-00c04fd430c8/Images/Primary?tag=secret-tag&api_key=abc123"
        ),
        "thumbnail for item 6ba7b810 (Primary)"
    );
    assert_eq!(
        super::diagnostic_subject(
            "https://resolver.example/admin/api/v2/video-phash/thumbnail?video_id=telegram%3Ac%3A1"
        ),
        "thumbnail for media telegram:c:1"
    );
    let fallback = super::diagnostic_subject("https://cdn.example/poster.jpg?token=xyz");
    assert_eq!(fallback, "thumbnail from cdn.example");
    assert!(!fallback.contains("xyz"));
    assert_eq!(super::diagnostic_subject("not a url"), "thumbnail");
}

#[test]
fn retry_invalidates_tagged_and_untagged_cache_keys() {
    let variants =
        cache_url_variants("https://media.example/Items/abc/Images/Primary?tag=opaque&quality=90");
    assert_eq!(variants.len(), 2);
    assert_eq!(
        variants[1],
        "https://media.example/Items/abc/Images/Primary?quality=90"
    );
    assert!(cache_url_variants("").is_empty());
}

#[test]
fn retry_removes_existing_tagged_and_untagged_cache_entries() {
    let url = format!(
        "https://media.example/Items/retry-test/Images/Primary?tag=retry-{}&quality=90",
        std::process::id()
    );
    let paths = cache_url_variants(&url)
        .iter()
        .map(|variant| super::url_to_cache_path_without_create(variant))
        .collect::<Vec<_>>();
    for path in &paths {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"stale-error-cache-entry").unwrap();
    }

    super::invalidate_cached_image(&url);

    assert!(paths.iter().all(|path| !path.exists()));
}

#[test]
fn access_denied_and_missing_are_not_retried() {
    assert!(!retryable_image_status(reqwest::StatusCode::FORBIDDEN));
    assert!(!retryable_image_status(reqwest::StatusCode::NOT_FOUND));
    assert!(!retryable_image_status(reqwest::StatusCode::UNAUTHORIZED));
    assert!(retryable_image_status(
        reqwest::StatusCode::TOO_MANY_REQUESTS
    ));
    assert!(retryable_image_status(
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    ));
}

#[test]
fn image_decoder_accepts_supported_images_and_rejects_invalid_or_oversized_data() {
    let mut valid = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 2)
        .write_to(&mut valid, image::ImageFormat::Png)
        .unwrap();
    assert!(decode_dynamic_image(valid.get_ref()).is_some());
    assert!(decode_dynamic_image(b"<html>not an image</html>").is_none());

    let mut oversized = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(8193, 1)
        .write_to(&mut oversized, image::ImageFormat::Png)
        .unwrap();
    assert!(decode_dynamic_image(oversized.get_ref()).is_none());
}

#[test]
fn corrupt_cache_recovery_removes_only_the_bad_entry() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "adult-hub-thumbnail-corrupt-cache-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let corrupt = directory.join("corrupt.png");
    let neighbor = directory.join("unrelated.png");
    std::fs::write(&corrupt, b"not an image").unwrap();
    std::fs::write(&neighbor, b"leave this cache entry alone").unwrap();

    super::discard_corrupt_cache_entry(
        "https://media.example/Items/12345678-1234-4234-8234-123456789012/Images/Primary",
        &corrupt,
    );

    assert!(!corrupt.exists());
    assert!(neighbor.exists());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn cache_limit_label_keeps_the_stored_megabytes() {
    assert_eq!(super::format_cache_limit(0), "Off (RAM only)");
    assert_eq!(super::format_cache_limit(-1), "Off (RAM only)");
    assert_eq!(super::format_cache_limit(512), "512 MB");
    assert_eq!(super::format_cache_limit(1024), "1 GB");
    assert_eq!(super::format_cache_limit(1536), "1.5 GB");
    assert_eq!(super::format_cache_limit(20480), "20 GB");
}

#[test]
fn atomic_cache_write_leaves_no_partial_entry_behind() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "adult-hub-thumbnail-atomic-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("thumbnail.png");

    assert!(super::write_cache_atomically(
        &path,
        b"complete image bytes"
    ));

    assert_eq!(std::fs::read(&path).unwrap(), b"complete image bytes");
    let leftovers = std::fs::read_dir(&directory)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path() != path)
        .count();
    assert_eq!(leftovers, 0);
    std::fs::remove_dir_all(directory).unwrap();
}

fn png_bytes(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    use image::ImageEncoder;
    let pixels = vec![color; (width * height) as usize]
        .into_iter()
        .flatten()
        .collect::<Vec<u8>>();
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
        .unwrap();
    encoded
}

#[test]
fn artwork_is_decoded_once_at_the_requested_width() {
    let artwork = super::decode_artwork(&png_bytes(800, 1200, [200, 100, 50, 255]), 400)
        .expect("decoded artwork");
    assert_eq!((artwork.width, artwork.height), (400, 600));
    assert!(!artwork.poor);
}

#[test]
fn tiny_or_black_artwork_is_flagged_as_poor() {
    let tiny = super::decode_artwork(&png_bytes(100, 150, [200, 200, 200, 255]), 480)
        .expect("tiny artwork");
    assert!(tiny.poor);

    let black =
        super::decode_artwork(&png_bytes(800, 1200, [0, 0, 0, 255]), 480).expect("black artwork");
    assert!(black.poor);
}

#[test]
fn artwork_is_never_upscaled() {
    let artwork = super::decode_artwork(&png_bytes(320, 480, [120, 180, 200, 255]), 960)
        .expect("decoded artwork");
    assert_eq!((artwork.width, artwork.height), (320, 480));
}

#[test]
fn artwork_width_is_only_added_to_artwork_routes() {
    assert_eq!(
        super::with_artwork_width("https://hub.example/api/v1/artwork/video/abc/primary", 480),
        "https://hub.example/api/v1/artwork/video/abc/primary?w=480"
    );
    assert_eq!(
        super::with_artwork_width("https://cdn.example/media/foo.jpg", 480),
        "https://cdn.example/media/foo.jpg"
    );
    assert_eq!(
        super::with_artwork_width(
            "https://hub.example/api/v1/artwork/video/abc/primary?w=1280",
            480
        ),
        "https://hub.example/api/v1/artwork/video/abc/primary?w=1280"
    );
}

#[test]
fn memory_cache_entry_is_shared_across_width_requests() {
    assert_eq!(
        super::memory_cache_key(
            "https://hub.example/api/v1/artwork/video/a/primary?w=480",
            480
        ),
        super::memory_cache_key("https://hub.example/api/v1/artwork/video/a/primary", 480)
    );
    assert_ne!(
        super::memory_cache_key("https://hub.example/api/v1/artwork/video/a/primary", 480),
        super::memory_cache_key("https://hub.example/api/v1/artwork/video/a/primary", 1280)
    );
}

#[test]
fn conditional_artwork_request_only_carries_a_real_etag() {
    assert_eq!(
        crate::thumbnails::conditional_headers(Some("\"abc123\"")),
        Some(("If-None-Match", "\"abc123\"".to_string()))
    );
    assert_eq!(crate::thumbnails::conditional_headers(Some("   ")), None);
    assert_eq!(crate::thumbnails::conditional_headers(None), None);
}

#[test]
fn cached_artwork_is_revalidated_only_after_the_window() {
    use std::time::Duration;
    assert!(!crate::thumbnails::should_revalidate_cached_artwork(None));
    assert!(!crate::thumbnails::should_revalidate_cached_artwork(Some(
        Duration::from_secs(60)
    )));
    assert!(crate::thumbnails::should_revalidate_cached_artwork(Some(
        Duration::from_secs(7 * 60 * 60)
    )));
}

#[test]
fn only_the_canonical_phash_route_falls_back_to_the_legacy_prefix() {
    let canonical =
        "http://resolver.local/api/v1/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3";
    assert_eq!(
        crate::thumbnails::legacy_phash_fallback(canonical).as_deref(),
        Some(
            "http://resolver.local/admin/api/v2/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3"
        )
    );

    for untouched in [
        "http://resolver.local/api/v1/artwork/video/x/poster?w=480",
        "http://resolver.local/admin/api/v2/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3",
        "http://cdn.local/poster.jpg",
    ] {
        assert_eq!(
            crate::thumbnails::legacy_phash_fallback(untouched),
            None,
            "{untouched}"
        );
    }
}
