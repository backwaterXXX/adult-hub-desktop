//! Probing a remote stream for its real size and media type.

use crate::context::AppContext;
use adult_hub_client::TvItem;

/// Sizes below this are error documents, playlists or `.strm` referral bodies,
/// never the media itself. Same threshold the Details formatter uses.
const MIN_PLAUSIBLE_MEDIA_BYTES: u64 = adult_hub_client::TvItem::MIN_PLAUSIBLE_MEDIA_BYTES;

fn content_range_total_bytes(value: &str) -> Option<u64> {
    let total = value.rsplit('/').next()?.trim();
    if total == "*" {
        return None;
    }
    total.parse::<u64>().ok()
}

fn is_non_media_content_type(content_type: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    ct.starts_with("text/")
        || ct.contains("json")
        || ct.contains("xml")
        || ct.contains("mpegurl")
        || ct.contains("m3u")
}

/// Ask a stream URL for its total size with a `bytes=0-0` range probe. Only
/// the origin that issued the URL receives credentials; cross-origin redirects
/// are followed without auth headers. Also used by the connection diagnostics
/// as a stream-access check.
pub(crate) fn probe_remote_media_size_detailed(
    url: &str,
    extra_headers: &[String],
) -> std::result::Result<u64, String> {
    let original = url::Url::parse(url).map_err(|_| "invalid stream URL".to_string())?;
    if !matches!(original.scheme(), "http" | "https") {
        return Err("stream URL must use HTTP or HTTPS".to_string());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| format!("could not build HTTP client: {error}"))?;
    let mut current = original.clone();
    for _ in 0..=3 {
        let mut request = client
            .get(current.clone())
            .header(reqwest::header::RANGE, "bytes=0-0");
        if current.origin() == original.origin() {
            for header in extra_headers {
                if let Some((name, value)) = header.split_once(':') {
                    request = request.header(name.trim(), value.trim());
                }
            }
        }
        let response = request
            .send()
            .map_err(|error| format!("request failed: {error}"))?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| "redirect without a usable Location header".to_string())?
                .to_owned();
            let next = response
                .url()
                .join(&location)
                .map_err(|_| "invalid redirect target".to_string())?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err("redirect target must use HTTP or HTTPS".to_string());
            }
            current = next;
            continue;
        }
        let status = response.status();
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if is_non_media_content_type(&content_type) {
            return Err(format!("server answered {content_type} instead of media"));
        }
        if let Some(total) = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(content_range_total_bytes)
            && total >= MIN_PLAUSIBLE_MEDIA_BYTES
        {
            return Ok(total);
        }
        if let Some(len) = response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            && len >= MIN_PLAUSIBLE_MEDIA_BYTES
        {
            return Ok(len);
        }
        let content_type = if content_type.is_empty() {
            "unknown content-type"
        } else {
            content_type.as_str()
        };
        return Err(format!(
            "no byte range reported (HTTP {status}, {content_type})"
        ));
    }
    Err("redirect limit exceeded".to_string())
}

pub(crate) fn probe_remote_media_size(url: &str, extra_headers: &[String]) -> Option<u64> {
    probe_remote_media_size_detailed(url, extra_headers).ok()
}

/// Trusted media size, tried in order: completed download, the active player
/// stream, then the resolver stream URL.
pub(super) fn resolve_real_media_size(
    item: &TvItem,
    ctx: &AppContext,
    session: Option<&adult_hub_storage::Session>,
) -> Option<u64> {
    if let Some(done) = ctx
        .download_manager
        .history_items()
        .into_iter()
        .find(|entry| entry.item_id == item.id)
    {
        if done.file_size_bytes >= MIN_PLAUSIBLE_MEDIA_BYTES {
            return Some(done.file_size_bytes);
        }
        if let Ok(meta) = std::fs::metadata(&done.file_path)
            && meta.len() >= MIN_PLAUSIBLE_MEDIA_BYTES
        {
            return Some(meta.len());
        }
    }

    let playing_matches = ctx
        .playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|playing| playing.id == item.id);
    if playing_matches
        && let Some(player) = &ctx.player
        && let Some(size) = player.get_u64("file-size")
        && size >= MIN_PLAUSIBLE_MEDIA_BYTES
    {
        return Some(size);
    }

    let session = session?;

    if item.is_telegram() {
        if let Ok(client) = adult_hub_client::AdultHubClient::new(&session.server_url) {
            let client = client.with_token(&session.access_token);
            let mut probe_item = item.clone();
            if let Ok(descriptor) = crate::playback::resolve_playback_descriptor(
                &client,
                &mut probe_item,
                &ctx.local_store,
            ) && let Ok((stream_url, _method, headers)) =
                crate::playback::resolve_adult_hub_stream_target(&client, &descriptor, None)
                && let Some(size) = probe_remote_media_size(&stream_url, &headers)
            {
                return Some(size);
            }
        }
    }

    None
}

#[cfg(test)]
mod stream_probe_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0_u8; 2048];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://{address}/stream"), handle)
    }

    #[test]
    fn stream_probe_reports_content_range_size() {
        let (url, server) = serve_once(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-0/10000000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX",
        );
        let size = probe_remote_media_size_detailed(&url, &[]).expect("range probe succeeds");
        assert_eq!(size, 10_000_000);
        let _ = server.join();
    }

    #[test]
    fn stream_probe_reports_http_status_on_failure() {
        let (url, server) = serve_once(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/problem+json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        let error = probe_remote_media_size_detailed(&url, &[]).expect_err("403 must fail");
        assert!(error.contains("403"), "{error}");
        let _ = server.join();
    }
}
