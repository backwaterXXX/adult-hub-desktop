//! HTTP fetching with retries, size limits and failure classification.

use std::io::Read;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::CARD_ARTWORK_WIDTH;
use super::cache_disk::{cached_entry_age, load_cached_artwork, store_cached_artwork};
use super::cache_memory::{STAT_DOWNLOADS, decode_permit, network_permit, record_decode};
use super::decode::{
    DecodedArtwork, artwork_from_rgba, decode_dynamic_image, rgba_from_dynamic, rgba_is_poor,
    with_artwork_width,
};
use super::resolver::{resolver_auth_token, resolver_base_url};

const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

pub(crate) const MAX_CONCURRENT_IMAGE_DOWNLOADS: usize = 6;

fn http_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(5))
                // Handle redirects explicitly: reqwest cannot know that the
                // custom X-Emby-Token header is a credential.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()
        })
        .as_ref()
}

pub(crate) fn is_resolver_origin_request(
    original: &url::Url,
    current: &url::Url,
    base: &str,
) -> bool {
    let Ok(configured) = url::Url::parse(base) else {
        return false;
    };
    original.origin() == current.origin() && original.origin() == configured.origin()
}

pub(crate) fn is_non_image_content_type(value: &str) -> bool {
    let content_type = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    content_type.starts_with("text/")
        || content_type == "application/json"
        || content_type.ends_with("+json")
        || content_type == "application/xml"
        || content_type.ends_with("+xml")
}

pub(crate) fn retryable_image_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

#[derive(Debug)]
pub(crate) enum ImageRequestError {
    Transport(reqwest::Error),
    InvalidRedirect,
    RedirectLimit,
}

/// Classified reason an artwork fetch did not produce a usable image. The
/// diagnostics surface reports the category and HTTP code (where one exists)
/// plus the stage that failed, so "download failed" is no longer the only
/// answer available to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbnailFailure {
    InvalidUrl,
    HttpStatus(u16),
    NonImageContentType(String),
    TooLarge,
    EmptyBody,
    ReadBody,
    Timeout,
    Connect,
    Request,
    InvalidRedirect,
    RedirectLimit,
    Decode,
}

impl ThumbnailFailure {
    /// True for outages that a later background attempt can plausibly clear.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Timeout
            | Self::Connect
            | Self::Request
            | Self::EmptyBody
            | Self::ReadBody
            | Self::RedirectLimit => true,
            Self::HttpStatus(status) => *status == 408 || *status == 429 || *status >= 500,
            _ => false,
        }
    }

    pub fn stage(&self) -> &'static str {
        match self {
            Self::InvalidUrl => "artwork selection",
            Self::Decode => "decode",
            _ => "download",
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::InvalidUrl => "no usable artwork URL".into(),
            Self::HttpStatus(status) => format!("HTTP {status}"),
            Self::NonImageContentType(content_type) => {
                format!("server answered {content_type} instead of an image")
            }
            Self::TooLarge => "image exceeded the 10 MB limit".into(),
            Self::EmptyBody => "empty image response".into(),
            Self::ReadBody => "failed to read image response".into(),
            Self::Timeout => "request timed out".into(),
            Self::Connect => "could not connect to image server".into(),
            Self::Request => "request failed".into(),
            Self::InvalidRedirect => "invalid or unsafe redirect".into(),
            Self::RedirectLimit => "redirect limit exceeded".into(),
            Self::Decode => {
                "response could not be decoded (unsupported format or invalid data)".into()
            }
        }
    }
}

pub(crate) fn send_image_request(
    url: &str,
    token: Option<&str>,
) -> Result<reqwest::blocking::Response, ImageRequestError> {
    send_image_request_conditional(url, token, None)
}

/// `If-None-Match` for a cached image, when the server named an ETag for it.
/// Anything else means the request is unconditional and the server answers 200
/// with the whole file.
pub(crate) fn conditional_headers(etag: Option<&str>) -> Option<(&'static str, String)> {
    etag.filter(|value| !value.trim().is_empty())
        .map(|value| ("If-None-Match", value.trim().to_string()))
}

/// Same as [`send_image_request`], plus an optional `If-None-Match` header so an
/// unchanged artwork answers 304 instead of a full body.
pub(crate) fn send_image_request_conditional(
    url: &str,
    token: Option<&str>,
    if_none_match: Option<&str>,
) -> Result<reqwest::blocking::Response, ImageRequestError> {
    let original = url::Url::parse(url).map_err(|_| ImageRequestError::InvalidRedirect)?;
    if !matches!(original.scheme(), "http" | "https")
        || !original.username().is_empty()
        || original.password().is_some()
    {
        return Err(ImageRequestError::InvalidRedirect);
    }
    let resolver_base = resolver_base_url()
        .read()
        .map(|base| base.clone())
        .unwrap_or_default();
    let mut current = original.clone();
    for redirect_count in 0..=5 {
        let mut request = http_client()
            .ok_or(ImageRequestError::InvalidRedirect)?
            .get(current.clone());
        // Keep credentials on the matching configured service origin only. A
        // redirect to a CDN or other host is fetched without auth headers.
        if is_resolver_origin_request(&original, &current, &resolver_base) {
            let resolver_token = resolver_auth_token()
                .read()
                .ok()
                .and_then(|value| value.clone())
                .or_else(|| token.map(str::to_owned));
            if let Some(token) = resolver_token.filter(|value| !value.is_empty()) {
                request = request
                    .header("X-Emby-Token", &token)
                    .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
            }
            if let Some((name, value)) = conditional_headers(if_none_match) {
                request = request.header(name, value);
            }
        }
        let response = request.send().map_err(ImageRequestError::Transport)?;
        if !response.status().is_redirection() {
            return Ok(response);
        }
        if redirect_count == 5 {
            return Err(ImageRequestError::RedirectLimit);
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(ImageRequestError::InvalidRedirect)?;
        let next = response
            .url()
            .join(location)
            .map_err(|_| ImageRequestError::InvalidRedirect)?;
        if !matches!(next.scheme(), "http" | "https")
            || !next.username().is_empty()
            || next.password().is_some()
        {
            return Err(ImageRequestError::InvalidRedirect);
        }
        current = next;
    }
    Err(ImageRequestError::RedirectLimit)
}

fn download_image_bytes(url: &str, token: Option<&str>) -> Result<Vec<u8>, ThumbnailFailure> {
    let _network = network_permit();
    let mut downloaded_bytes = None;
    let mut final_failure = ThumbnailFailure::Request;
    for attempt in 0..2 {
        match send_image_request(url, token) {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    let content_type = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default();
                    if is_non_image_content_type(content_type) {
                        final_failure = ThumbnailFailure::NonImageContentType(
                            content_type
                                .split(';')
                                .next()
                                .unwrap_or("unknown")
                                .trim()
                                .to_owned(),
                        );
                        break;
                    }
                    if resp
                        .content_length()
                        .is_some_and(|size| size > MAX_IMAGE_BYTES as u64)
                    {
                        final_failure = ThumbnailFailure::TooLarge;
                        break;
                    }
                    let mut bytes = Vec::new();
                    let mut limited_response = resp.take(MAX_IMAGE_BYTES as u64 + 1);
                    match limited_response.read_to_end(&mut bytes) {
                        Ok(_) if !bytes.is_empty() && bytes.len() <= MAX_IMAGE_BYTES => {
                            downloaded_bytes = Some(bytes);
                            break;
                        }
                        Ok(_) if bytes.len() > MAX_IMAGE_BYTES => {
                            final_failure = ThumbnailFailure::TooLarge;
                            break;
                        }
                        Ok(_) if attempt < 1 => {
                            std::thread::sleep(Duration::from_millis(180 * (attempt + 1) as u64));
                            continue;
                        }
                        Ok(_) => {
                            final_failure = ThumbnailFailure::EmptyBody;
                            break;
                        }
                        Err(_) if attempt < 1 => {
                            std::thread::sleep(Duration::from_millis(180 * (attempt + 1) as u64));
                            continue;
                        }
                        Err(_) => {
                            final_failure = ThumbnailFailure::ReadBody;
                            break;
                        }
                    }
                }
                let retryable = retryable_image_status(status);
                if retryable && attempt < 1 {
                    std::thread::sleep(Duration::from_millis(180 * (attempt + 1) as u64));
                    continue;
                }
                final_failure = ThumbnailFailure::HttpStatus(status.as_u16());
                break;
            }
            Err(ImageRequestError::Transport(error)) => {
                let retryable = error.is_timeout() || error.is_connect() || error.is_request();
                if retryable && attempt < 1 {
                    std::thread::sleep(Duration::from_millis(180 * (attempt + 1) as u64));
                    continue;
                }
                final_failure = if error.is_timeout() {
                    ThumbnailFailure::Timeout
                } else if error.is_connect() {
                    ThumbnailFailure::Connect
                } else {
                    ThumbnailFailure::Request
                };
                break;
            }
            Err(ImageRequestError::InvalidRedirect) => {
                final_failure = ThumbnailFailure::InvalidRedirect;
                break;
            }
            Err(ImageRequestError::RedirectLimit) => {
                final_failure = ThumbnailFailure::RedirectLimit;
                break;
            }
        }
    }
    let Some(bytes) = downloaded_bytes else {
        let subject = diagnostic_subject(url);
        if let ThumbnailFailure::HttpStatus(404) = final_failure {
            static SEEN_404: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
            let is_new = {
                let mut guard = SEEN_404
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let set = guard.get_or_insert_with(std::collections::HashSet::new);
                if set.len() > 200 {
                    set.clear();
                }
                set.insert(subject.clone())
            };
            if is_new {
                crate::log_debug(&format!("artwork not found (HTTP 404): {subject}"));
                crate::diagnostics::GLOBAL_LOG
                    .w("Thumbnail", &format!("{subject}: HTTP 404 not found"));
            }
        } else {
            crate::log_debug(&format!(
                "thumbnail fetch failed: {stage} - {detail}",
                stage = final_failure.stage(),
                detail = final_failure.label()
            ));
            crate::diagnostics::GLOBAL_LOG.w(
                "Thumbnail",
                &format!(
                    "{subject}: {stage} failed: {detail}",
                    stage = final_failure.stage(),
                    detail = final_failure.label()
                ),
            );
        }
        return Err(final_failure);
    };
    Ok(bytes)
}

/// The legacy Resolver route for the same artwork, derived from a canonical
/// pHash thumbnail URL. `None` when the URL is not a pHash thumbnail at all, so
/// no other artwork request is ever retried against the old prefix.
pub(crate) fn legacy_phash_fallback(url: &str) -> Option<String> {
    url.contains("/api/v1/video-phash/thumbnail").then(|| {
        url.replacen(
            "/api/v1/video-phash/thumbnail",
            "/admin/api/v2/video-phash/thumbnail",
            1,
        )
    })
}

/// ETag last seen per artwork URL, kept for the life of the process. The disk
/// cache stays a plain image file, so nothing has to change on disk.
fn artwork_etags() -> &'static Mutex<std::collections::HashMap<String, String>> {
    static ETAGS: OnceLock<Mutex<std::collections::HashMap<String, String>>> = OnceLock::new();
    ETAGS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub(crate) fn remember_artwork_etag(url: &str, etag: &str) {
    if let Ok(mut etags) = artwork_etags().lock() {
        if etags.len() > 512 {
            etags.clear();
        }
        etags.insert(url.to_string(), etag.to_string());
    }
}

pub(crate) fn known_artwork_etag(url: &str) -> Option<String> {
    artwork_etags()
        .lock()
        .ok()
        .and_then(|etags| etags.get(url).cloned())
}

/// Whether a cached image is old enough to ask the server again. The window is
/// deliberately long: this protects against artwork replaced under the same
/// URL, not against the cache itself.
const ARTWORK_REVALIDATE_AFTER: Duration = Duration::from_secs(6 * 60 * 60);

pub(crate) fn should_revalidate_cached_artwork(age: Option<Duration>) -> bool {
    matches!(age, Some(age) if age >= ARTWORK_REVALIDATE_AFTER)
}

/// Fetch (or reuse from disk) artwork and return it decoded once, at most
/// `max_width` pixels wide, together with the "poor artwork" verdict.
pub fn fetch_and_cache_artwork(
    url: &str,
    token: Option<&str>,
    max_width: u32,
) -> Result<DecodedArtwork, ThumbnailFailure> {
    fetch_image_artwork(url, token, max_width, true, true)
}

/// Variant for screens the user returns to (details): when the cached image is
/// older than the revalidation window, ask the server whether it changed
/// (`If-None-Match` when an ETag is known) instead of trusting the cache
/// forever. A 304 — or any failure — keeps the cached image, so a flaky server
/// never blanks a poster.
pub fn fetch_and_cache_artwork_revalidated(
    url: &str,
    token: Option<&str>,
    max_width: u32,
) -> Result<DecodedArtwork, ThumbnailFailure> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ThumbnailFailure::InvalidUrl);
    }
    let request_url = with_artwork_width(url, max_width);
    let Some(cached) = load_cached_artwork(&request_url, max_width) else {
        return fetch_image_artwork(url, token, max_width, true, true);
    };
    if !should_revalidate_cached_artwork(cached_entry_age(&request_url)) {
        return Ok(cached);
    }
    match revalidate_artwork(&request_url, token, max_width) {
        Some(fresh) => Ok(fresh),
        None => Ok(cached),
    }
}

/// One conditional request for a cached image. `None` means "keep the cached
/// image": the server said 304, or the request failed.
fn revalidate_artwork(
    request_url: &str,
    token: Option<&str>,
    max_width: u32,
) -> Option<DecodedArtwork> {
    let etag = known_artwork_etag(request_url);
    let response = send_image_request_conditional(request_url, token, etag.as_deref()).ok()?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_MODIFIED {
        return None;
    }
    if !status.is_success() {
        return None;
    }
    if let Some(etag) = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
    {
        remember_artwork_etag(request_url, etag);
    }
    let mut bytes = Vec::new();
    let mut limited = response.take(MAX_IMAGE_BYTES as u64 + 1);
    limited.read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let image = rgba_from_dynamic(decode_dynamic_image(&bytes)?);
    let poor = rgba_is_poor(&image);
    store_cached_artwork(request_url, &image);
    crate::diagnostics::GLOBAL_LOG.i(
        "Thumbnail",
        &format!(
            "{}: revalidated artwork replaced the cached copy",
            diagnostic_subject(request_url)
        ),
    );
    Some(artwork_from_rgba(image, max_width, poor))
}

/// Connection diagnostic fetch: fresh download, failure reported by category,
/// HTTP code and stage instead of a bare success flag.
pub fn probe_image(url: &str, token: Option<&str>) -> Result<(), ThumbnailFailure> {
    fetch_image_artwork(url, token, CARD_ARTWORK_WIDTH, false, false).map(|_| ())
}

fn fetch_image_artwork(
    url: &str,
    token: Option<&str>,
    max_width: u32,
    allow_cached_image: bool,
    request_derivative: bool,
) -> Result<DecodedArtwork, ThumbnailFailure> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ThumbnailFailure::InvalidUrl);
    }
    let request_url = if request_derivative {
        with_artwork_width(url, max_width)
    } else {
        url.to_owned()
    };
    if allow_cached_image && let Some(artwork) = load_cached_artwork(&request_url, max_width) {
        return Ok(artwork);
    }

    STAT_DOWNLOADS.fetch_add(1, Ordering::Relaxed);
    let bytes = match download_image_bytes(&request_url, token) {
        Ok(bytes) => bytes,
        // A canonical pHash thumbnail route that does not exist on this
        // Resolver (pre-0.8.6) is asked once on the legacy prefix; every other
        // 404 is final.
        Err(ThumbnailFailure::HttpStatus(404)) => match legacy_phash_fallback(&request_url) {
            Some(legacy) => download_image_bytes(&legacy, token)?,
            None => return Err(ThumbnailFailure::HttpStatus(404)),
        },
        Err(other) => return Err(other),
    };
    let image = {
        let _permit = decode_permit();
        let started = std::time::Instant::now();
        let decoded = rgba_from_dynamic(decode_dynamic_image(&bytes).ok_or_else(|| {
            crate::log_debug("thumbnail decode failed");
            crate::diagnostics::GLOBAL_LOG.w(
                "Thumbnail",
                &format!(
                    "{}: decode failed: {detail}",
                    diagnostic_subject(&request_url),
                    detail = ThumbnailFailure::Decode.label()
                ),
            );
            ThumbnailFailure::Decode
        })?);
        record_decode(started);
        decoded
    };
    let poor = rgba_is_poor(&image);
    if allow_cached_image {
        store_cached_artwork(&request_url, &image);
    }
    crate::diagnostics::GLOBAL_LOG.i(
        "Thumbnail",
        &format!(
            "{}: image downloaded and decoded successfully ({} bytes)",
            diagnostic_subject(&request_url),
            bytes.len()
        ),
    );
    Ok(artwork_from_rgba(image, max_width, poor))
}

/// Compact, credential-free identity of the image subject for diagnostics.
/// Item image URLs contribute the leading item GUID characters and the image
/// type; everything else contributes only the host. Query parameters (image
/// tags, api keys) are never included.
pub(crate) fn diagnostic_subject(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return "thumbnail".to_string();
    };
    let segments = parsed
        .path_segments()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if let Some(items_index) = segments
        .iter()
        .rposition(|segment| segment.eq_ignore_ascii_case("Items"))
        && let Some(id) = segments.get(items_index + 1)
        && !id.is_empty()
    {
        let short_id = id.chars().take(8).collect::<String>();
        let image_type = segments.get(items_index + 3).filter(|_| {
            segments
                .get(items_index + 2)
                .is_some_and(|segment| segment.eq_ignore_ascii_case("Images"))
        });
        return match image_type {
            Some(image_type) => format!("thumbnail for item {short_id} ({image_type})"),
            None => format!("thumbnail for item {short_id}"),
        };
    }
    if let Some(video_id) = parsed
        .query_pairs()
        .find(|(key, _)| key == "video_id")
        .map(|(_, value)| value.chars().take(24).collect::<String>())
    {
        return format!("thumbnail for media {video_id}");
    }
    match parsed.host_str() {
        Some(host) => format!("thumbnail from {host}"),
        None => "thumbnail".to_string(),
    }
}
