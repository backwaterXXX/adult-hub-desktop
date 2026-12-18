//! Adult Hub API client.
//!
//! Shared types (client, errors, retry/transport helpers) live here; the
//! endpoint method groups are `impl` blocks in the sibling modules.

use crate::policy::{ServiceUrl, ServiceUrlPolicy, ServiceUrlValidation};
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::AUTHORIZATION;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use thiserror::Error;
use url::Url;

// ---------------------------------------------------------------------------
// Error Types
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum AdultHubError {
    #[error("invalid service URL: {0}")]
    InvalidUrl(String),

    #[error("origin mismatch: expected {expected}, got {actual}")]
    OriginMismatch { expected: String, actual: String },

    #[error("unauthorized (HTTP {status}): {message}")]
    Unauthorized { status: u16, message: String },

    #[error("not found (HTTP 404): {0}")]
    NotFound(String),

    /// A 0.7.x resolver answers a path it does not serve by redirecting it to
    /// its admin API (for example `/api/v1/catalog/discover` ->
    /// `/admin/api/v1/catalog/discover`). The header is verified: same origin,
    /// same path with an `/admin` prefix, same query. Anything else stays an
    /// ordinary `Api` error, so a proxy, a `/login` redirect or a different
    /// port is never mistaken for a missing feature.
    #[error("legacy redirect to the admin API (HTTP {status}): {location}")]
    LegacyAdminRedirect { status: u16, location: String },

    #[error("rate limited (HTTP 429): {0}")]
    RateLimited(String),

    #[error("conflict (HTTP 409): {0}")]
    Conflict(String),

    #[error("payload too large: response exceeded {limit} bytes")]
    PayloadTooLarge { limit: usize },

    #[error("api error (HTTP {status}): {message}")]
    Api {
        status: u16,
        message: String,
        code: Option<String>,
    },

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

impl AdultHubError {
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, AdultHubError::Unauthorized { .. })
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(self, AdultHubError::RateLimited(_))
    }

    /// True when the server answered 404. Callers that probe an optional
    /// endpoint use this to tell "this server does not have it" apart from an
    /// authentication, validation or transport failure, which must never be
    /// silently downgraded to "unsupported".
    pub fn is_not_found(&self) -> bool {
        matches!(self, AdultHubError::NotFound(_))
    }

    /// True when the endpoint as a whole is not available on this server.
    ///
    /// Only two proven outcomes qualify: a 404 (the route is not served) and
    /// [`AdultHubError::LegacyAdminRedirect`], the verified 0.7.x redirect to
    /// this server's own admin API. Any other 3xx — `/login`, a proxy, a
    /// foreign host, a changed scheme or port, a 304 — stays an ordinary API
    /// error, as do authentication, network, validation and 5xx failures:
    /// those must remain visible instead of silently disabling a feature for
    /// the rest of the session.
    pub fn is_endpoint_unavailable(&self) -> bool {
        matches!(
            self,
            AdultHubError::NotFound(_) | AdultHubError::LegacyAdminRedirect { .. }
        )
    }

    pub fn is_retryable(&self) -> bool {
        match self {
            AdultHubError::RateLimited(_) => true,
            AdultHubError::Api { status, .. } => *status >= 500,
            AdultHubError::Http(err) => err.is_connect() || err.is_timeout(),
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, AdultHubError>;

mod api_types;
pub use api_types::*;

mod artwork;
mod auth;
mod catalog;
mod handoff;
mod inflight;
pub use handoff::HandoffCommand;
mod library;
mod quality;
pub use quality::{PLAYBACK_QUALITY_METRICS_VERSION, PlaybackQualityReport};
mod streams;
mod taxonomy;

pub use inflight::{InFlightGuard, InFlightSlot};
#[derive(Clone)]
pub struct AdultHubClient {
    client: Client,
    stream_client: Client,
    service_url: ServiceUrl,
    parsed_base_url: Url,
    token: Arc<RwLock<Option<String>>>,
    device_name: Option<String>,
    device_id: Option<String>,
}

/// The blocking API and streaming clients shared by every `AdultHubClient`
/// that targets the same origin.
type ClientPair = (Client, Client);

/// Bound on how many origins keep a client pair alive. Desktop use has one or
/// two; the cap only stops long-lived test processes (one mock origin per
/// test) from accumulating runtimes.
const MAX_SHARED_CLIENT_ORIGINS: usize = 32;

/// Returns the shared `(api, stream)` client pair for `origin`, building it on
/// first use. On a poisoned pool lock a private pair is built instead of
/// failing the request.
fn shared_client_pair(origin: &str) -> Result<ClientPair> {
    static POOL: std::sync::OnceLock<std::sync::Mutex<HashMap<String, ClientPair>>> =
        std::sync::OnceLock::new();
    let pool = POOL.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let Ok(mut pool) = pool.lock() else {
        return build_client_pair();
    };
    if let Some(pair) = pool.get(origin) {
        return Ok(pair.clone());
    }
    let pair = build_client_pair()?;
    if pool.len() >= MAX_SHARED_CLIENT_ORIGINS {
        pool.clear();
    }
    pool.insert(origin.to_string(), pair.clone());
    Ok(pair)
}

fn build_client_pair() -> Result<ClientPair> {
    // Client for ordinary API calls (discovery, login, catalog) with safe timeouts.
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(AdultHubError::Http)?;

    // Dedicated client for media streaming. Bounded connect_timeout (10s) and
    // redirects disabled, but NO total timeout so that long media playback
    // sessions and seeking are never terminated after 30 seconds.
    let stream_client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(AdultHubError::Http)?;

    Ok((client, stream_client))
}

/// Exponential backoff with jitter for retryable transport/server failures:
/// 150 ms, 300 ms, 600 ms… capped at 2 s.
fn retry_backoff(attempt: usize) -> Duration {
    const BASE_MS: u64 = 150;
    const MAX_BACKOFF: Duration = Duration::from_secs(2);
    let exponential = BASE_MS.saturating_mul(1u64 << (attempt.saturating_sub(1)).min(4));
    // Sub-millisecond clock jitter keeps concurrent workers from retrying in
    // lockstep without pulling in a randomness dependency.
    let jitter = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos() % 250) as u64;
    Duration::from_millis(exponential + jitter).min(MAX_BACKOFF)
}

/// Parses a `Retry-After` header value: delta-seconds or an HTTP-date
/// (RFC 7231), as the remaining wait from now.
fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let deadline = parse_http_date(value)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    deadline.checked_sub(now.as_secs()).map(Duration::from_secs)
}

/// Parses an IMF-fixdate such as `Sun, 06 Nov 1994 08:49:37 GMT` into a unix
/// timestamp. Two-digit years from the obsolete formats are not handled.
fn parse_http_date(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let _day_name = parts.next()?;
    let day: u32 = parts.next()?.trim_end_matches(',').parse().ok()?;
    let month = month_index(parts.next()?)? as u64;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut time_parts = parts.next()?.split(':');
    let hour: u64 = time_parts.next()?.parse().ok()?;
    let minute: u64 = time_parts.next()?.parse().ok()?;
    let second: u64 = time_parts.next()?.parse().ok()?;
    if !matches!(parts.next(), Some("GMT") | None) {
        return None;
    }
    if !(1900..=9999).contains(&year) || day == 0 || day > 31 {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month as i64, day as i64);
    Some(days as u64 * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn month_index(name: &str) -> Option<u8> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    Some(MONTHS.iter().position(|m| m.eq_ignore_ascii_case(name))? as u8 + 1)
}

/// Days since 1970-01-01 for a proleptic Gregorian date
/// (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Recognises the one redirect shape a 0.7.x resolver produces for a path it
/// does not serve: a 307/308 to the same origin, with `/admin` prefixed to the
/// requested path and the query left untouched.
///
/// Returns the resolved location (path and query only, no origin and no
/// credentials) when the header matches exactly, otherwise `None`. The
/// redirect is never followed: the caller only needs to know that the endpoint
/// is missing.
pub(crate) fn legacy_admin_redirect(
    request_url: &Url,
    status: u16,
    location: Option<&str>,
) -> Option<String> {
    if !matches!(status, 307 | 308) {
        return None;
    }
    let location = location?.trim();
    if location.is_empty() {
        return None;
    }
    // A relative Location resolves against the request, which is exactly how a
    // server-issued header has to be read.
    let target = request_url.join(location).ok()?;
    if target.origin() != request_url.origin()
        || target.scheme() != request_url.scheme()
        || target.host_str() != request_url.host_str()
        || target.port_or_known_default() != request_url.port_or_known_default()
    {
        return None;
    }
    let expected_path = format!("/admin{}", request_url.path());
    if target.path() != expected_path || target.query() != request_url.query() {
        return None;
    }
    Some(match target.query() {
        Some(query) => format!("{}?{query}", target.path()),
        None => target.path().to_string(),
    })
}

impl fmt::Debug for AdultHubClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_token = self.token.read().map(|t| t.is_some()).unwrap_or(false);
        f.debug_struct("AdultHubClient")
            .field("base_url", &self.service_url.normalized)
            .field("origin", &self.service_url.origin)
            .field("device_name", &self.device_name)
            .field("device_id", &self.device_id)
            .field("has_token", &has_token)
            .finish()
    }
}
impl AdultHubClient {
    /// Creates a new `AdultHubClient` targeting the given server base URL.
    ///
    /// Validates the URL according to `ServiceUrlPolicy` (rejecting public cleartext HTTP,
    /// credentials, fragments, queries) and initializes clients with redirects disabled
    /// to prevent credential or token forwarding across origins.
    ///
    /// Distinguishes between ordinary API calls (bounded connect and request timeouts)
    /// and long-running streaming requests (bounded connect timeout, but no overall request timeout
    /// so full media playback sessions and seeking are never terminated after 30 seconds).
    pub fn new(base_url: &str) -> Result<Self> {
        let service_url = match ServiceUrlPolicy::inspect(base_url, false) {
            ServiceUrlValidation::Valid(v) => v,
            ServiceUrlValidation::Invalid(err) => return Err(AdultHubError::InvalidUrl(err)),
        };

        let parsed_base_url = Url::parse(&service_url.normalized)
            .map_err(|e| AdultHubError::InvalidUrl(e.to_string()))?;

        // Blocking reqwest clients each own a tokio runtime, and every
        // `AdultHubClient` used identical timeout and redirect settings, so
        // building a fresh pair per request only threw away the connection
        // pool (a new TCP + TLS handshake per navigation). One pair per origin
        // is shared instead; bearer tokens are attached per request and are
        // never part of the client itself.
        let (client, stream_client) = shared_client_pair(&service_url.origin)?;

        Ok(Self {
            client,
            stream_client,
            service_url,
            parsed_base_url,
            token: Arc::new(RwLock::new(None)),
            device_name: None,
            device_id: None,
        })
    }

    /// Returns a reference to the HTTP client used for ordinary API operations (with bounded timeouts).
    pub fn api_client(&self) -> &Client {
        &self.client
    }

    /// Returns a reference to the HTTP client used for long-running streaming operations (no total timeout).
    pub fn stream_client(&self) -> &Client {
        &self.stream_client
    }

    /// Discovers server capabilities without requiring an authenticated client instance.
    pub fn discover(base_url: &str) -> Result<ApiVersionResponse> {
        let client = Self::new(base_url)?;
        client.discover_version()
    }

    /// Configures default device credentials for authentication flows.
    pub fn with_device_info(
        mut self,
        device_name: Option<String>,
        device_id: Option<String>,
    ) -> Self {
        self.device_name = device_name;
        self.device_id = device_id;
        self
    }

    /// Configures an initial Bearer access token.
    pub fn with_token(self, token: impl Into<String>) -> Self {
        let token_val = token.into();
        if let Ok(mut guard) = self.token.write() {
            *guard = if token_val.trim().is_empty() {
                None
            } else {
                Some(token_val.trim().to_string())
            };
        }
        self
    }

    /// Sets or clears the active Bearer access token.
    pub fn set_token(&self, token: Option<String>) {
        if let Ok(mut guard) = self.token.write() {
            *guard = token.and_then(|t| {
                let trimmed = t.trim().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                }
            });
        }
    }

    /// Returns the currently configured Bearer access token if present.
    pub fn token(&self) -> Option<String> {
        self.token.read().ok().and_then(|t| t.clone())
    }

    /// The normalized base URL (without trailing slash).
    pub fn base_url(&self) -> &str {
        &self.service_url.normalized
    }

    /// The canonical origin (scheme://host:port).
    pub fn origin(&self) -> &str {
        &self.service_url.origin
    }

    /// Constructs a slash-safe URL strictly bounded to the configured single origin.
    pub fn build_url(&self, endpoint: &str) -> Result<Url> {
        let clean_base = self.service_url.normalized.trim_end_matches('/');
        let clean_endpoint = endpoint.trim_start_matches('/');
        if clean_endpoint.split('/').any(|s| s == "." || s == "..") {
            return Err(AdultHubError::InvalidUrl(
                "dot segments are forbidden in endpoints".into(),
            ));
        }
        let raw = if clean_endpoint.is_empty() {
            clean_base.to_string()
        } else {
            format!("{clean_base}/{clean_endpoint}")
        };

        let parsed = Url::parse(&raw).map_err(|e| AdultHubError::InvalidUrl(e.to_string()))?;

        // Strict single-origin check: scheme, host, and port must match base URL
        if parsed.scheme() != self.parsed_base_url.scheme()
            || parsed.host_str() != self.parsed_base_url.host_str()
            || parsed.port_or_known_default() != self.parsed_base_url.port_or_known_default()
        {
            return Err(AdultHubError::OriginMismatch {
                expected: self.service_url.origin.clone(),
                actual: parsed.origin().ascii_serialization(),
            });
        }

        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(AdultHubError::InvalidUrl(
                "embedded credentials / userinfo are not permitted".into(),
            ));
        }

        Ok(parsed)
    }

    fn read_bounded_bytes(res: &mut Response, max_bytes: usize) -> Result<Vec<u8>> {
        if let Some(cl) = res.content_length() {
            if cl > max_bytes as u64 {
                return Err(AdultHubError::PayloadTooLarge { limit: max_bytes });
            }
        }
        use std::io::Read;
        let mut buffer = Vec::new();
        let mut limited = res.take((max_bytes + 1) as u64);
        limited
            .read_to_end(&mut buffer)
            .map_err(AdultHubError::Io)?;
        if buffer.len() > max_bytes {
            return Err(AdultHubError::PayloadTooLarge { limit: max_bytes });
        }
        Ok(buffer)
    }

    fn read_error_body_lossy(res: &mut Response, max_bytes: usize) -> Result<String> {
        use std::io::Read;
        let mut err_buf = Vec::new();
        let mut limited_err = res.take((max_bytes + 1) as u64);
        limited_err
            .read_to_end(&mut err_buf)
            .map_err(AdultHubError::Io)?;
        Ok(String::from_utf8_lossy(&err_buf[..err_buf.len().min(max_bytes)]).into_owned())
    }

    fn extract_error_detail(status_code: u16, err_text: &str) -> String {
        if let Ok(prob) = serde_json::from_str::<ProblemDetails>(err_text) {
            prob.detail
                .or(prob.error)
                .or(prob.message)
                .or(prob.title)
                .unwrap_or_else(|| format!("HTTP {status_code}"))
        } else if !err_text.trim().is_empty() {
            err_text.chars().take(250).collect()
        } else {
            format!("HTTP {status_code}")
        }
    }

    fn attach_auth(&self, builder: RequestBuilder) -> RequestBuilder {
        if let Ok(guard) = self.token.read() {
            if let Some(token) = guard.as_deref() {
                if !token.is_empty() {
                    return builder.header(AUTHORIZATION, format!("Bearer {token}"));
                }
            }
        }
        builder
    }

    fn handle_response<T: for<'de> Deserialize<'de>>(
        &self,
        mut res: Response,
        request_url: Option<&Url>,
    ) -> Result<T> {
        let status = res.status();
        let status_code = status.as_u16();

        if status.is_success() {
            const MAX_API_JSON_BYTES: usize = 8 * 1024 * 1024;
            let bytes = Self::read_bounded_bytes(&mut res, MAX_API_JSON_BYTES)?;
            let body = serde_json::from_slice::<T>(&bytes).map_err(AdultHubError::Serialization)?;
            return Ok(body);
        }

        // Classified before the body is read: the observed 0.7.x reply has an
        // empty body, and only a verified same-origin `/admin` target may be
        // downgraded to "this endpoint does not exist".
        if let Some(location) = request_url.and_then(|url| {
            legacy_admin_redirect(
                url,
                status_code,
                res.headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok()),
            )
        }) {
            return Err(AdultHubError::LegacyAdminRedirect {
                status: status_code,
                location,
            });
        }

        const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
        let err_text =
            Self::read_error_body_lossy(&mut res, MAX_ERROR_BODY_BYTES).unwrap_or_default();
        let mut code_out = None;
        let detail = if let Ok(prob) = serde_json::from_str::<ProblemDetails>(&err_text) {
            code_out = prob.code;
            prob.detail
                .or(prob.error)
                .or(prob.message)
                .or(prob.title)
                .unwrap_or_else(|| format!("HTTP {status_code}"))
        } else if !err_text.trim().is_empty() {
            err_text.chars().take(250).collect()
        } else {
            format!("HTTP {status_code}")
        };

        match status_code {
            401 | 403 => Err(AdultHubError::Unauthorized {
                status: status_code,
                message: detail,
            }),
            404 => Err(AdultHubError::NotFound(detail)),
            409 => Err(AdultHubError::Conflict(detail)),
            429 => Err(AdultHubError::RateLimited(detail)),
            _ => Err(AdultHubError::Api {
                status: status_code,
                message: detail,
                code: code_out,
            }),
        }
    }

    fn get_json_with_retry<T: for<'de> Deserialize<'de>>(&self, url: Url, auth: bool) -> Result<T> {
        const MAX_ATTEMPTS: usize = 3;
        // A server that asks for a long pause is honoured only up to this cap:
        // the caller is a UI worker, so waiting minutes would be worse than
        // surfacing the rate limit.
        const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut req = self.client.get(url.clone());
            if auth {
                req = self.attach_auth(req);
            }
            // `Retry-After` must be read before the response is consumed; it
            // only steers the next sleep and never leaks into the error value
            // callers match on.
            let mut rate_limit_wait: Option<Duration> = None;
            let outcome = match req.send() {
                Ok(res) => {
                    rate_limit_wait = res
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(parse_retry_after)
                        .map(|delay| delay.min(MAX_RETRY_AFTER));
                    self.handle_response(res, Some(&url))
                }
                Err(err) => Err(AdultHubError::Http(err)),
            };
            match outcome {
                Ok(val) => return Ok(val),
                Err(err) if attempt < MAX_ATTEMPTS && err.is_retryable() => {
                    let delay = match (&err, rate_limit_wait) {
                        (AdultHubError::RateLimited(_), Some(server_asked)) => server_asked,
                        _ => retry_backoff(attempt),
                    };
                    std::thread::sleep(delay);
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Queries `GET /api/v1/version` for API version, capabilities, and service status.
    pub fn discover_version(&self) -> Result<ApiVersionResponse> {
        let url = self.build_url("/api/v1/version")?;
        self.get_json_with_retry(url, false)
    }

    /// Returns the current bearer authorization header value (e.g. `Bearer <token>`) if set.
    pub fn auth_header_value(&self) -> Option<String> {
        if let Ok(guard) = self.token.read() {
            if let Some(token) = guard.as_deref() {
                if !token.is_empty() {
                    return Some(format!("Bearer {token}"));
                }
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Unit & Integration Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod artwork_tests;
#[cfg(test)]
mod auth_tests;
#[cfg(test)]
mod catalog_tests;
#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod downloads_tests;
#[cfg(test)]
mod library_tests;
#[cfg(test)]
mod playback_tests;
#[cfg(test)]
mod quality_tests;
#[cfg(test)]
mod serde_tests;
#[cfg(test)]
mod version_tests;
