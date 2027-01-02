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

/// Header a stream request names its playback session with.
///
/// It is the only transport the resolver accepts for this: `playback_advice_scope.py` reads
/// exactly this name, refuses a query parameter instead, and `telegram_stream.py` retires the
/// window a seek leaves behind (`_cancel_superseded_session_locked`) only for a request that
/// named the session it is superseding. Without a name every abandoned window keeps pulling
/// blocks for a position nobody watches, and `adaptive_buffering` describes whichever key
/// streamed last rather than the film in front of the viewer.
pub(crate) const PLAYBACK_SESSION_HEADER: &str = "X-Playback-Session-Id";

/// The session the opening mpv is holding streams under.
///
/// Written where a file is handed to mpv and nowhere earlier: a resolve that lost the race to
/// a later opening would otherwise rename the session of the film on screen, and the quality
/// switch and the report that read it back would then name a session no range of this film was
/// ever booked under.
static PLAYBACK_SESSION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Whether the backend would accept this id on both of its routes.
///
/// The stream header takes `[A-Za-z0-9_-]{8,64}` (`playback_advice_scope.py`), the quality
/// report body the stricter `[A-Fa-f0-9-]{16,64}` (`desktop_api.py`). One session has to be
/// legal in both, or the usage rows booked during playback and the report that explains them
/// name two different sessions. Anything else is dropped rather than rewritten: a header the
/// server silently ignores is worse than an absent one, because the request then looks bound
/// while it is not.
pub(crate) fn session_id_is_usable(id: &str) -> bool {
    matches!(id.len(), 16..=64) && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// A fresh session id for one opening: random, unguessable, and never kept across a run.
///
/// The resolver accepts a name the client invented and issues none, so this is a bare UUID -
/// no account, no film and nothing the viewer cares about is derivable from it, and it dies
/// with the process.
pub(crate) fn new_playback_session() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The session of the opening mpv holds, if one was ever named.
pub(crate) fn current_playback_session() -> Option<String> {
    PLAYBACK_SESSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Names the session the opening mpv is about to hold, clearing it for an opening that has
/// no session to name.
///
/// A file played directly was not handed out by the resolver, so its ranges must not be
/// booked under the film that played before it.
pub(crate) fn use_playback_session(session: Option<&str>) {
    *PLAYBACK_SESSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = session
        .filter(|id| session_id_is_usable(id))
        .map(str::to_string);
}

/// Adds the session header to a list of mpv headers, once and never a rejected id.
pub(crate) fn with_playback_session_id(
    mut headers: Vec<String>,
    session: Option<&str>,
) -> Vec<String> {
    let Some(id) = session.filter(|id| session_id_is_usable(id)) else {
        return headers;
    };
    headers.retain(|line| {
        !line
            .split_once(':')
            .is_some_and(|(name, _)| name.eq_ignore_ascii_case(PLAYBACK_SESSION_HEADER))
    });
    // One header line per request and no comma inside it: mpv splits `http-header-fields` on
    // the comma, so a second line or an embedded one would be read as another header.
    headers.push(format!("{PLAYBACK_SESSION_HEADER}: {id}"));
    headers
}

/// The exact header list one opening hands mpv.
///
/// Every start path composes its transport headers here, so the list a stream is opened with
/// and the list a rendition switch reopens it with cannot drift apart into two shapes.
pub(crate) fn stream_headers_for_opening(
    base_headers: &[String],
    required_headers: &[String],
    session: Option<&str>,
) -> Vec<String> {
    with_playback_session_id(
        route_playback_headers(base_headers, required_headers),
        session,
    )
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

/// The session a desktop opening streams under, checked against the two shapes the backend
/// accepts and, wherever libmpv can run, against the wire itself.
#[cfg(test)]
mod playback_session_tests {
    use super::*;
    use adult_hub_client::{AdultHubClient, PlaybackDescriptorDto};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Every test here reads and writes the one process-wide slot, so they take turns.
    static SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const ID: &str = "0e9d3f1a-2b4c-4d5e-8f90-112233445566";
    const OTHER: &str = "11111111-2222-3333-4444-555555555555";

    fn slot() -> std::sync::MutexGuard<'static, ()> {
        SLOT.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn session_lines(lines: &[String]) -> Vec<&String> {
        lines
            .iter()
            .filter(|line| {
                line.split_once(':')
                    .is_some_and(|(name, _)| name.eq_ignore_ascii_case(PLAYBACK_SESSION_HEADER))
            })
            .collect()
    }

    /// The request line plus every header line of one connection.
    fn request_lines(request: &str) -> Vec<String> {
        request
            .lines()
            .take_while(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect()
    }

    fn header_value(lines: &[String], wanted: &str) -> Option<String> {
        lines.iter().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case(wanted)
                .then(|| value.trim().to_string())
        })
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let mut bytes: Vec<u8> = Vec::new();
        let mut chunk = [0_u8; 1024];
        while bytes.len() < 65536 {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    bytes.extend_from_slice(&chunk[..read]);
                    if bytes
                        .windows(4)
                        .any(|window| window == b"\r\n\r\n".as_slice())
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// A synthesised WAV, so libmpv has real bytes to read and nobody's material is involved.
    fn pcm_wav(samples: u32) -> Vec<u8> {
        let data_len = samples * 2;
        let mut out: Vec<u8> = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&8000u32.to_le_bytes());
        out.extend_from_slice(&16000u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend((0..samples).flat_map(|sample| (sample as i16).to_le_bytes()));
        out
    }

    fn serve(stream: &mut TcpStream, body: &[u8], request: &str) {
        let start = request
            .lines()
            .skip(1)
            .find(|line| {
                line.split_once(':')
                    .is_some_and(|(name, _)| name.eq_ignore_ascii_case("range"))
            })
            .and_then(|line| line.split_once(':')?.1.trim().strip_prefix("bytes="))
            .and_then(|spec| spec.split('-').next())
            .and_then(|from| from.parse::<usize>().ok())
            .unwrap_or(0)
            .min(body.len().saturating_sub(1));
        let reply = format!(
            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len() - 1,
            body.len(),
            body.len() - start
        );
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.write_all(&body[start..]);
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }

    fn wait_for(read: impl Fn() -> usize, done: impl Fn(usize) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let value = read();
            if done(value) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn an_opening_names_a_session_both_backend_routes_accept() {
        let _guard = slot();
        let session = new_playback_session();
        assert_eq!(
            session.len(),
            36,
            "a bare UUID, nothing derived from the viewer"
        );
        // The stream route takes `[A-Za-z0-9_-]{8,64}` (`playback_advice_scope.py`) and the
        // report body the stricter `[A-Fa-f0-9-]{16,64}` (`desktop_api.py`); one id has to
        // satisfy both or the ranges booked during playback and the report explaining them
        // name two sessions.
        assert!(session_id_is_usable(&session), "{session} is not shippable");
        assert_ne!(
            session,
            new_playback_session(),
            "two openings share nothing"
        );
        use_playback_session(Some(&session));
        assert_eq!(
            current_playback_session().as_deref(),
            Some(session.as_str()),
            "the slot holds the name this opening was given"
        );
    }

    #[test]
    fn the_headers_a_start_hands_mpv_carry_one_session_and_no_other() {
        let _guard = slot();
        let live = new_playback_session();
        use_playback_session(Some(&live));
        let headers = stream_headers_for_opening(
            &[
                "Authorization: Bearer stale_token".to_string(),
                "User-Agent: AdultHub/1.0".to_string(),
                format!("x-playback-session-id: {OTHER}"),
            ],
            &["Authorization: Bearer live_token".to_string()],
            current_playback_session().as_deref(),
        );
        let named = session_lines(&headers);
        assert_eq!(named.len(), 1, "one session per request, never a stack");
        assert_eq!(named[0], &format!("{PLAYBACK_SESSION_HEADER}: {live}"));
        assert!(headers.contains(&"Authorization: Bearer live_token".to_string()));
        assert!(headers.contains(&"User-Agent: AdultHub/1.0".to_string()));
        assert!(
            !headers.iter().any(|line| line.contains("stale_token")),
            "the outgoing token must not survive into this opening"
        );
        assert!(
            !headers.iter().any(|line| line.contains(OTHER)),
            "a name installed earlier must not be sent beside this opening's own"
        );
        assert!(
            !headers.iter().any(|line| line.contains(',')),
            "mpv splits http-header-fields on the comma"
        );
    }

    #[test]
    fn a_name_the_backend_would_drop_is_left_off_and_a_direct_opening_inherits_none() {
        let _guard = slot();
        let rejected: Vec<String> = vec![
            String::new(),
            "short".to_string(),
            "z".repeat(7),                           // below both minimums
            "z".repeat(65),                          // above both maximums
            "not-hex-at-all-0000000000".to_string(), // stream charset, report charset no
            format!("{ID} "),
            format!("{ID},X-Other: 1"),
        ];
        for id in rejected {
            assert!(!session_id_is_usable(&id), "{id:?} must never be sent");
            let headers = stream_headers_for_opening(
                &[],
                &["Authorization: Bearer t".to_string()],
                Some(id.as_str()),
            );
            assert!(
                session_lines(&headers).is_empty(),
                "{id:?} leaked a session header"
            );
        }
        // A file played directly was not handed out by the resolver: its opening has no
        // session, and the film that played before it must not be named in its requests.
        use_playback_session(Some(ID));
        assert_eq!(current_playback_session().as_deref(), Some(ID));
        use_playback_session(None);
        assert_eq!(current_playback_session(), None);
        let headers = stream_headers_for_opening(
            &[],
            &["Authorization: Bearer t".to_string()],
            current_playback_session().as_deref(),
        );
        assert!(session_lines(&headers).is_empty());
    }

    #[test]
    fn an_opening_that_never_handed_a_file_over_leaves_the_live_session_alone() {
        let _guard = slot();
        let watching = new_playback_session();
        // The viewer reached this film and mpv holds its file: the slot names this opening.
        use_playback_session(Some(&watching));
        // A resolve started earlier finishes now. It owns a name of its own, but publishing is
        // the handoff's job and this request is no longer allowed to hand anything over.
        let abandoned = new_playback_session();
        let headers = stream_headers_for_opening(&[], &[], Some(abandoned.as_str()));
        assert_eq!(
            current_playback_session().as_deref(),
            Some(watching.as_str()),
            "a resolve that lost the race cannot rename the session on screen"
        );
        assert_eq!(
            session_lines(&headers).len(),
            1,
            "the ranges it did open still name its own session"
        );
    }

    #[test]
    fn a_desktop_opening_streams_under_one_session_across_a_rotated_token() {
        let _guard = slot();
        let body = pcm_wav(24000);
        let body_len = body.len();
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let address = listener.local_addr().expect("the loopback address");
        let _ = listener.set_nonblocking(true);
        let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let stopping = Arc::new(AtomicBool::new(false));
        {
            let seen = seen.clone();
            let stopping = stopping.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(30);
                while !stopping.load(Ordering::Relaxed) && Instant::now() < deadline {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let request = read_head(&mut stream);
                    let is_stream = request
                        .lines()
                        .next()
                        .is_some_and(|line| line.contains("/playback/stream/"));
                    serve(&mut stream, &body, &request);
                    if is_stream {
                        seen.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(request_lines(&request));
                    }
                }
            });
        }
        let sighted = || {
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        };

        let session = new_playback_session();
        use_playback_session(Some(&session));
        let client = AdultHubClient::new(format!("http://{address}").as_str())
            .expect("a client for the loopback server")
            .with_token("test-token");
        let descriptor = PlaybackDescriptorDto {
            video_id: "telegram:wire".into(),
            stream_path: Some("/api/v1/playback/stream/telegram%3Awire".into()),
            mime_type: Some("audio/wav".into()),
            duration_seconds: Some(3.0),
            file_size_bytes: Some(body_len as u64),
            width: None,
            height: None,
            renditions: Vec::new(),
            sources: Vec::new(),
        };
        let (url, _method, required_headers) =
            resolve_adult_hub_stream_target(&client, &descriptor, None)
                .expect("the descriptor resolves to a same-origin stream");
        let stream_prefix = format!("http://{address}/api/v1/playback/stream/");
        assert!(url.starts_with(stream_prefix.as_str()));
        let headers = stream_headers_for_opening(
            &["Authorization: Bearer stale_token".to_string()],
            &required_headers,
            current_playback_session().as_deref(),
        );
        assert_eq!(session_lines(&headers).len(), 1);

        let Ok(player) = adult_hub_player::Player::new() else {
            log::warn!("libmpv is unavailable here: only the header list was checked");
            stopping.store(true, Ordering::Relaxed);
            return;
        };
        player
            .load_with_start(&url, &headers, None)
            .expect("mpv accepts the stream");
        assert!(
            wait_for(sighted, |count| count >= 1),
            "libmpv never opened the stream at all"
        );
        let opened = sighted();

        // A seek has to reopen the stream once its token expired: the window the outgoing
        // position leaves behind is only retireable while the incoming request names the same
        // session, so a rotation moves the token and leaves the name exactly where it was.
        player.rotate_stream_bearer("test-token", "rotated-token", |target| {
            target == url.as_str()
        });
        player
            .seek_absolute(0.4)
            .expect("the seek after a rotation reopened the stream");
        assert!(
            wait_for(sighted, |count| count > opened),
            "the seek after a rotation never reached the server"
        );

        let sightings = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        stopping.store(true, Ordering::Relaxed);
        assert!(
            sightings.len() >= 2,
            "an opening and its reopen are two connections, saw {}",
            sightings.len()
        );
        let mut rotated = false;
        for lines in &sightings {
            let target = lines
                .first()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or_default();
            assert!(
                target.starts_with("/api/v1/playback/stream/"),
                "mpv asked for {target}"
            );
            assert!(
                !target.contains(session.as_str()) && !target.contains("token"),
                "the session and the token ride in headers, never in the address: {target}"
            );
            let named = session_lines(lines);
            assert_eq!(
                named.len(),
                1,
                "one session header per connection, got {lines:?}"
            );
            assert_eq!(
                named[0],
                &format!("{PLAYBACK_SESSION_HEADER}: {session}"),
                "every range this stream opened names the session of its opening"
            );
            let auth = header_value(lines, "authorization").unwrap_or_default();
            assert!(
                !auth.contains("stale_token"),
                "a superseded token leaked: {auth}"
            );
            rotated |= auth.contains("rotated-token");
        }
        assert!(
            rotated,
            "the reopen after a rotation did not carry the new token to the server"
        );
        assert_eq!(
            current_playback_session().as_deref(),
            Some(session.as_str()),
            "a seek inside one opening stays inside one session"
        );
    }

    #[test]
    fn two_recovery_reopens_replay_the_bound_session_and_keep_the_pause() {
        let _guard = slot();
        let body = pcm_wav(24000);
        let body_len = body.len();
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let address = listener.local_addr().expect("the loopback address");
        let _ = listener.set_nonblocking(true);
        let seen: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let stopping = Arc::new(AtomicBool::new(false));
        {
            let seen = seen.clone();
            let stopping = stopping.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(60);
                while !stopping.load(Ordering::Relaxed) && Instant::now() < deadline {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let request = read_head(&mut stream);
                    let is_stream = request
                        .lines()
                        .next()
                        .is_some_and(|line| line.contains("/playback/stream/"));
                    serve(&mut stream, &body, &request);
                    if is_stream {
                        seen.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(request_lines(&request));
                    }
                }
            });
        }
        let sighted = || {
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        };

        let session = new_playback_session();
        use_playback_session(Some(&session));
        let client = AdultHubClient::new(format!("http://{address}").as_str())
            .expect("a client for the loopback server")
            .with_token("test-token");
        let descriptor = PlaybackDescriptorDto {
            video_id: "telegram:wire".into(),
            stream_path: Some("/api/v1/playback/stream/telegram%3Awire".into()),
            mime_type: Some("audio/wav".to_string()),
            duration_seconds: Some(3.0),
            file_size_bytes: Some(body_len as u64),
            width: None,
            height: None,
            renditions: Vec::new(),
            sources: Vec::new(),
        };
        let (url, _method, required_headers) =
            resolve_adult_hub_stream_target(&client, &descriptor, None)
                .expect("the descriptor resolves to a same-origin stream");
        let headers = stream_headers_for_opening(
            &["Authorization: Bearer test-token".to_string()],
            &required_headers,
            current_playback_session().as_deref(),
        );

        let Ok(player) = adult_hub_player::Player::new() else {
            log::warn!("libmpv is unavailable here: only the header list was checked");
            stopping.store(true, Ordering::Relaxed);
            return;
        };
        // Count landed files straight off the libmpv queue: this is the event
        // stream the polling handler reads, marker clearing included.
        let loaded = std::cell::Cell::new(0usize);
        let count_loaded = || {
            for event in player.events().try_iter() {
                if matches!(event, adult_hub_player::PlayerEvent::FileLoaded { .. }) {
                    loaded.set(loaded.get() + 1);
                }
            }
            loaded.get()
        };

        player
            .load_with_start(&url, &headers, None)
            .expect("mpv accepts the stream");
        assert!(
            wait_for(count_loaded, |count| count >= 1),
            "the opening never loaded"
        );
        assert!(
            wait_for(sighted, |count| count >= 1),
            "libmpv never opened the stream at all"
        );

        // The viewer pauses, then two automatic retries fire: the exact shape
        // of the recovery sequence after a network change.
        player.set_pause(true).expect("the viewer can pause");
        player
            .retry_current_at(0.5)
            .expect("the first retry reopens the source");
        assert!(
            wait_for(count_loaded, |count| count >= 2),
            "the first retry never landed"
        );
        assert!(
            player.is_paused(),
            "the reopen after the end-file stop resumed a paused viewer"
        );
        assert!(
            wait_for(|| player.reopen_pending() as usize, |pending| pending == 0),
            "the event thread never settled the reopen marker at FileLoaded"
        );
        player
            .retry_current_at(1.0)
            .expect("the second retry reopens the source");
        assert!(
            wait_for(count_loaded, |count| count >= 3),
            "the second retry never landed"
        );
        assert!(
            wait_for(sighted, |count| count >= 3),
            "a retry never reached the server"
        );
        assert!(
            player.is_paused(),
            "the second reopen handed the stream back unpaused"
        );

        let sightings = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        stopping.store(true, Ordering::Relaxed);
        assert!(
            sightings.len() >= 3,
            "an opening and two retries are three connections, saw {}",
            sightings.len()
        );
        for lines in &sightings {
            let named = session_lines(lines);
            assert_eq!(
                named.len(),
                1,
                "one session header per connection, got {lines:?}"
            );
            assert_eq!(
                named[0],
                &format!("{PLAYBACK_SESSION_HEADER}: {session}"),
                "every retry replays the session the opening bound"
            );
        }
        assert_eq!(
            current_playback_session().as_deref(),
            Some(session.as_str()),
            "retries under one roof never re-issue the session"
        );
    }
}
