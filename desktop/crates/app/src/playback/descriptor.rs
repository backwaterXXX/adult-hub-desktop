//! Turning a catalogue row into the URL and headers mpv should play.

use adult_hub_client::TvItem;

/// Try to remap a stale local item id to a canonical catalog item by exact title
/// (and closest duration). Returns the canonical id on success and migrates the
/// local progress/history rows in the same step.
pub(crate) fn remap_stale_catalog_item(
    client: &adult_hub_client::AdultHubClient,
    item: &mut TvItem,
    local_store: &adult_hub_storage::LocalStore,
) -> Option<String> {
    let title = item.title.trim();
    if title.is_empty() {
        return None;
    }
    let response = client
        .get_videos(&adult_hub_client::CatalogVideosQuery {
            offset: Some(0),
            limit: Some(10),
            q: Some(title),
            ..Default::default()
        })
        .ok()?;
    let duration = item
        .runtime_ticks
        .map(|ticks| (ticks / 10_000_000).max(0) as u64)
        .unwrap_or(0);
    let candidate = response.items.into_iter().find(|candidate| {
        candidate.title.trim().eq_ignore_ascii_case(title)
            && (duration == 0
                || candidate.duration_seconds == 0
                || candidate.duration_seconds.abs_diff(duration) <= 5)
    })?;
    let stale_id = item.id.clone();
    crate::log_debug(&format!(
        "catalog: remapped stale item {} to canonical {} by title",
        stale_id, candidate.id
    ));
    if let Err(error) = local_store.migrate_item_identity(&stale_id, &candidate.id) {
        crate::diagnostics::GLOBAL_LOG.w(
            "Catalog",
            &format!(
                "could not migrate local state {stale_id} -> {}: {error}",
                candidate.id
            ),
        );
    }
    item.id = candidate.id.clone();
    item.title = candidate.title;
    if item.source_provider.is_none() {
        item.source_provider = Some("adult_hub".into());
    }
    Some(candidate.id)
}

/// Resolve a playback descriptor for the item. Local resume/history rows written
/// by older releases may key a Telegram item by a legacy hash instead of the
/// canonical catalog id. When the server returns 404, retry once by exact title
/// (and closest duration) so those items remain playable.
pub(crate) fn resolve_playback_descriptor(
    client: &adult_hub_client::AdultHubClient,
    item: &mut TvItem,
    local_store: &adult_hub_storage::LocalStore,
    include_sources: bool,
) -> std::result::Result<adult_hub_client::PlaybackDescriptorDto, adult_hub_client::AdultHubError> {
    let get_descriptor = |client: &adult_hub_client::AdultHubClient, item_id: &str| {
        client.get_playback_descriptor_with_sources(item_id, include_sources)
    };
    match get_descriptor(client, &item.id) {
        Ok(descriptor) => Ok(descriptor),
        Err(err @ adult_hub_client::AdultHubError::NotFound(_)) => {
            if remap_stale_catalog_item(client, item, local_store).is_none() {
                return Err(err);
            }
            get_descriptor(client, &item.id)
        }
        Err(err) => Err(err),
    }
}

pub fn resolve_adult_hub_stream_target(
    client: &adult_hub_client::AdultHubClient,
    descriptor: &adult_hub_client::PlaybackDescriptorDto,
    selected_variant_id: Option<&str>,
) -> std::result::Result<(String, adult_hub_client::PlayMethod, Vec<String>), String> {
    let active_id = selected_variant_id.unwrap_or("original");
    let stream_path = if active_id != "original" {
        descriptor
            .rendition_by_id(active_id)
            .and_then(|rendition| rendition.stream_path.as_deref())
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .or_else(|| descriptor.default_stream_path())
            .ok_or_else(|| {
                format!("Selected rendition '{active_id}' is unavailable and no automatic stream is available")
            })?
    } else {
        descriptor.default_stream_path().ok_or_else(|| {
            "No stream path available in Adult Hub playback descriptor".to_string()
        })?
    };

    let trimmed = stream_path.trim();
    if trimmed.is_empty() {
        return Err("Stream path cannot be empty".to_string());
    }
    if trimmed.starts_with("//") {
        return Err("Protocol-relative stream URLs are not allowed".to_string());
    }

    let stream_url = client
        .resolve_stream_url(trimmed)
        .map_err(|e| format!("Invalid stream URL: {e}"))?;

    // `resolve_stream_url` already enforces the same scheme/host/port as the
    // client's base URL. Do not re-compare serialized origins here: url
    // omits default ports (e.g. :443), while ServiceUrl::origin keeps them,
    // which produced a false mismatch on HTTPS servers.

    let mut headers = Vec::new();
    if let Some(auth) = client.auth_header_value() {
        headers.push(format!("Authorization: {auth}"));
    } else if let Some(token) = client.token() {
        if !token.is_empty() {
            headers.push(format!("Authorization: Bearer {token}"));
        }
    }

    Ok((
        stream_url,
        adult_hub_client::PlayMethod::DirectPlay,
        headers,
    ))
}

/// Average bitrate of the rendition a switch is about to play, in bits per second.
///
/// A buffer ceiling is a byte count, so it is only meaningful at the bitrate it was
/// computed for; changing rendition changes the price of the same window. `original` is
/// the descriptor's own file, every other id a listed rendition. A rendition whose size
/// the server did not report gets no price: inventing one would install a budget
/// measured against a stream nobody measured.
pub(crate) fn rendition_bitrate_bps(
    descriptor: &adult_hub_client::PlaybackDescriptorDto,
    variant_id: &str,
) -> Option<f64> {
    let seconds = descriptor
        .duration_seconds
        .filter(|value| value.is_finite() && *value > 0.0)?;
    let bytes = if variant_id == "original" {
        descriptor.file_size_bytes
    } else {
        descriptor
            .rendition_by_id(variant_id)
            .and_then(|rendition| rendition.file_size_bytes)
    }?;
    (bytes > 0).then_some(bytes as f64 * 8.0 / seconds)
}

pub fn route_playback_headers(base_headers: &[String], required_headers: &[String]) -> Vec<String> {
    let mut stream_headers = Vec::new();
    for h in base_headers {
        if !h.to_ascii_lowercase().starts_with("authorization:") {
            stream_headers.push(h.clone());
        }
    }
    for h in required_headers {
        stream_headers.push(h.clone());
    }
    stream_headers
}

/// A descriptor may finish resolving while the session's access token rotates.
pub(super) fn use_current_stream_bearer(
    ctx: &crate::context::AppContext,
    owner: &adult_hub_storage::Session,
    stream_url: &str,
    headers: &mut [String],
) {
    let Some(current) = ctx.credential_store.get().ok().flatten() else {
        return;
    };
    if crate::download::same_session_account(&current, owner)
        && url::Url::parse(stream_url).is_ok_and(|url| {
            url.path().contains("/api/v1/playback/stream/")
                && url::Url::parse(&owner.server_url)
                    .is_ok_and(|server| server.origin() == url.origin())
        })
        && let Some(auth) = headers
            .iter_mut()
            .find(|line| line.starts_with("Authorization: Bearer "))
    {
        *auth = format!("Authorization: Bearer {}", current.access_token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_playback_resolution_and_auth_routing() {
        use adult_hub_client::{
            AdultHubClient, PlayMethod, PlaybackDescriptorDto, PlaybackRenditionDto,
        };

        let client = AdultHubClient::new("http://127.0.0.1:8090")
            .expect("valid client")
            .with_token("test_bearer_token_123");

        let descriptor = PlaybackDescriptorDto {
            video_id: "telegram:-100123456:789:012".into(),
            stream_path: Some("/api/v1/playback/stream/telegram%3A-100123456%3A789%3A012".into()),
            mime_type: Some("video/mp4".into()),
            duration_seconds: Some(120.0),
            file_size_bytes: Some(100_000_000),
            width: Some(1920),
            height: Some(1080),
            sources: Vec::new(),
            renditions: vec![
                PlaybackRenditionDto {
                    id: "1080p".into(),
                    label: "1080p Original".into(),
                    mime_type: Some("video/mp4".into()),
                    file_size_bytes: Some(100_000_000),
                    width: Some(1920),
                    height: Some(1080),
                    is_default: true,
                    stream_path: Some(
                        "/api/v1/playback/stream/telegram%3A-100123456%3A789%3A012?rendition=1080p"
                            .into(),
                    ),
                },
                PlaybackRenditionDto {
                    id: "720p".into(),
                    label: "720p".into(),
                    mime_type: Some("video/mp4".into()),
                    file_size_bytes: Some(50_000_000),
                    width: Some(1280),
                    height: Some(720),
                    is_default: false,
                    stream_path: Some(
                        "/api/v1/playback/stream/telegram%3A-100123456%3A789%3A012?rendition=720p"
                            .into(),
                    ),
                },
            ],
        };

        // 1. In API mode, default stream target resolution uses same-origin and passes Bearer auth
        let (url, play_method, auth_headers) =
            resolve_adult_hub_stream_target(&client, &descriptor, None)
                .expect("resolution succeeds");
        assert_eq!(
            url,
            "http://127.0.0.1:8090/api/v1/playback/stream/telegram%3A-100123456%3A789%3A012"
        );
        assert_eq!(play_method, PlayMethod::DirectPlay);
        assert_eq!(
            auth_headers,
            vec!["Authorization: Bearer test_bearer_token_123"]
        );

        // 2. Selected existing rendition routing
        let (r_url, _, _) = resolve_adult_hub_stream_target(&client, &descriptor, Some("720p"))
            .expect("rendition resolution succeeds");
        assert_eq!(
            r_url,
            "http://127.0.0.1:8090/api/v1/playback/stream/telegram%3A-100123456%3A789%3A012?rendition=720p"
        );

        // 3. A stale selection falls back to the automatic stream.
        let (fallback_url, _, _) =
            resolve_adult_hub_stream_target(&client, &descriptor, Some("nonexistent_quality"))
                .expect("automatic fallback succeeds");
        assert_eq!(fallback_url, url);

        let empty_path_descriptor = PlaybackDescriptorDto {
            video_id: "empty_path_vid".into(),
            stream_path: Some("/api/v1/playback/stream/default".into()),
            mime_type: None,
            duration_seconds: None,
            file_size_bytes: None,
            width: None,
            height: None,
            sources: Vec::new(),
            renditions: vec![PlaybackRenditionDto {
                id: "empty_rendition".into(),
                label: "Empty Rendition".into(),
                mime_type: None,
                file_size_bytes: None,
                width: None,
                height: None,
                is_default: false,
                stream_path: Some("   ".into()),
            }],
        };
        let (empty_path_fallback, _, _) = resolve_adult_hub_stream_target(
            &client,
            &empty_path_descriptor,
            Some("empty_rendition"),
        )
        .expect("an unusable rendition falls back to the automatic stream");
        assert_eq!(
            empty_path_fallback,
            "http://127.0.0.1:8090/api/v1/playback/stream/default"
        );

        // 4. Enforces single-origin client policy (rejects cross-origin stream path specifically)
        let hostile_descriptor = PlaybackDescriptorDto {
            video_id: "hostile".into(),
            stream_path: Some("https://evil.attacker.com/leak/stream.mp4".into()),
            mime_type: None,
            duration_seconds: None,
            file_size_bytes: None,
            width: None,
            height: None,
            sources: Vec::new(),
            renditions: Vec::new(),
        };
        let hostile_err = resolve_adult_hub_stream_target(&client, &hostile_descriptor, None)
            .expect_err("must reject cross-origin stream URL");
        assert!(hostile_err.to_ascii_lowercase().contains("origin mismatch"));

        // 5. Enforces rejection of protocol-relative stream URLs specifically
        let proto_rel_descriptor = PlaybackDescriptorDto {
            video_id: "proto_rel".into(),
            stream_path: Some("//evil.attacker.com/leak/stream.mp4".into()),
            mime_type: None,
            duration_seconds: None,
            file_size_bytes: None,
            width: None,
            height: None,
            sources: Vec::new(),
            renditions: Vec::new(),
        };
        let proto_rel_err = resolve_adult_hub_stream_target(&client, &proto_rel_descriptor, None)
            .expect_err("must reject protocol-relative stream URL");
        assert!(
            proto_rel_err
                .to_ascii_lowercase()
                .contains("protocol-relative")
        );

        // 6. HTTPS default port must not trigger a false origin mismatch:
        // url serializes the origin without :443 while ServiceUrl keeps it.
        let https_client = adult_hub_client::AdultHubClient::new("https://media.example")
            .expect("https base URL")
            .with_token("test_bearer_token_123");
        let default_port_descriptor = PlaybackDescriptorDto {
            video_id: "default-port".into(),
            stream_path: Some("/api/v1/playback/stream/default-port".into()),
            mime_type: None,
            duration_seconds: None,
            file_size_bytes: None,
            width: None,
            height: None,
            sources: Vec::new(),
            renditions: Vec::new(),
        };
        let (default_port_url, _, _) =
            resolve_adult_hub_stream_target(&https_client, &default_port_descriptor, None)
                .expect("default HTTPS port must be accepted");
        assert_eq!(
            default_port_url,
            "https://media.example/api/v1/playback/stream/default-port"
        );

        // 7. Header routing preserves the Authorization header produced by
        // the Adult Hub client.
        let api_headers = route_playback_headers(&[], &auth_headers);
        assert!(api_headers.contains(&"Authorization: Bearer test_bearer_token_123".to_string()));
    }

    #[test]
    fn a_rendition_is_priced_at_its_own_size_and_the_original_at_the_descriptors() {
        use adult_hub_client::{PlaybackDescriptorDto, PlaybackRenditionDto, PlaybackSourceDto};

        fn rendition(id: &str, size: Option<u64>) -> PlaybackRenditionDto {
            PlaybackRenditionDto {
                id: id.into(),
                label: id.into(),
                mime_type: Some("video/mp4".into()),
                file_size_bytes: size,
                width: Some(1280),
                height: Some(720),
                is_default: false,
                stream_path: Some(format!("/api/v1/playback/stream/x?rendition={id}")),
            }
        }

        fn descriptor(seconds: Option<f64>, original: Option<u64>) -> PlaybackDescriptorDto {
            PlaybackDescriptorDto {
                video_id: "telegram:-1:1:1".into(),
                stream_path: Some("/api/v1/playback/stream/x".into()),
                mime_type: Some("video/mp4".into()),
                duration_seconds: seconds,
                file_size_bytes: original,
                width: Some(1920),
                height: Some(1080),
                renditions: vec![
                    rendition("720p", Some(60_000_000)),
                    rendition("1080p", Some(120_000_000)),
                    rendition("sizeless", None),
                ],
                sources: vec![PlaybackSourceDto {
                    id: "mirror".into(),
                    label: "Mirror".into(),
                    renditions: vec![rendition("mirror-480p", Some(30_000_000))],
                }],
            }
        }

        let playing = descriptor(Some(100.0), Some(200_000_000));
        // 200 MB over 100 s is 16 Mbps, which is what the start path already prices at.
        assert_eq!(
            rendition_bitrate_bps(&playing, "original"),
            Some(16_000_000.0)
        );
        // Every rendition is a smaller stream, so its ceiling has to shrink with it.
        assert_eq!(rendition_bitrate_bps(&playing, "720p"), Some(4_800_000.0));
        assert_eq!(rendition_bitrate_bps(&playing, "1080p"), Some(9_600_000.0));
        // A rendition behind a source row is still the rendition that will play.
        assert_eq!(
            rendition_bitrate_bps(&playing, "mirror-480p"),
            Some(2_400_000.0)
        );
        // Never a price invented from the original's size for a stream nobody measured.
        assert_eq!(rendition_bitrate_bps(&playing, "sizeless"), None);
        assert_eq!(rendition_bitrate_bps(&playing, "4k"), None);
        // No seconds to divide a size into, or a zero-length file, is no price either.
        assert_eq!(
            rendition_bitrate_bps(&descriptor(None, Some(200_000_000)), "720p"),
            None
        );
        assert_eq!(
            rendition_bitrate_bps(&descriptor(Some(0.0), None), "original"),
            None
        );
        assert_eq!(
            rendition_bitrate_bps(&descriptor(Some(100.0), Some(0)), "original"),
            None
        );
    }

    #[test]
    fn test_route_playback_headers_filters_base_and_required_in_api_mode() {
        let base_headers = vec![
            "Authorization: Bearer stale_token".to_string(),
            "User-Agent: AdultHub/1.0".to_string(),
        ];
        let required_headers = vec![
            "Authorization: Bearer valid_api_token".to_string(),
            "X-Custom-Header: value".to_string(),
        ];
        let routed = route_playback_headers(&base_headers, &required_headers);
        // Base headers: User-Agent kept, stale Authorization filtered
        assert!(routed.contains(&"User-Agent: AdultHub/1.0".to_string()));
        assert!(!routed.contains(&"Authorization: Bearer stale_token".to_string()));

        // Required headers: Authorization and custom headers kept
        assert!(routed.contains(&"Authorization: Bearer valid_api_token".to_string()));
        assert!(routed.contains(&"X-Custom-Header: value".to_string()));
    }
}

#[cfg(test)]
mod remap_integration_tests {
    use super::*;
    use adult_hub_storage::LocalStore;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn respond(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }

    #[test]
    fn stale_id_is_remapped_by_title_and_progress_is_migrated() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0_u8; 4096];
                let count = stream.read(&mut buffer).unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..count]);
                let path = request.lines().next().unwrap_or_default();
                if path.contains("/playback/renditions/") && path.contains("legacy") {
                    respond(&mut stream, "404 Not Found", r#"{"error":"not found"}"#);
                } else if path.contains("/catalog/videos") {
                    respond(
                        &mut stream,
                        "200 OK",
                        r#"{"items":[{"id":"telegram:canonical","title":"Old Title","duration_seconds":120,"categories":[],"tags":[],"performers":[]}],"total_count":1,"offset":0,"limit":10,"has_more":false}"#,
                    );
                } else {
                    respond(
                        &mut stream,
                        "200 OK",
                        r#"{"video_id":"telegram:canonical","stream_path":"/api/v1/playback/stream/canonical","mime_type":"video/mp4","duration_seconds":120,"file_size_bytes":1000,"width":1920,"height":1080,"renditions":[]}"#,
                    );
                }
            }
        });

        let store = LocalStore::open_in_memory().unwrap();
        let old_id = "telegram:legacy";
        let new_id = "telegram:canonical";
        store
            .save_progress("local", old_id, 30_000, 120_000)
            .unwrap();
        let client = adult_hub_client::AdultHubClient::new(&format!("http://{address}"))
            .unwrap()
            .with_token("test-token");
        let mut item = TvItem::new(old_id, "Old Title");
        item.runtime_ticks = Some(120 * 10_000_000);

        let descriptor =
            resolve_playback_descriptor(&client, &mut item, &store, false).expect("remap succeeds");
        assert_eq!(item.id, new_id);
        assert_eq!(
            descriptor.stream_path.as_deref(),
            Some("/api/v1/playback/stream/canonical")
        );
        assert!(store.get_progress("local", old_id).unwrap().is_none());
        assert_eq!(
            store.get_progress("local", new_id).unwrap(),
            Some((30_000, 120_000))
        );
        let _ = server.join();
    }
}
