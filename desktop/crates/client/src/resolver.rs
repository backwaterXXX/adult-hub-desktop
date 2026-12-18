use crate::models::{
    CategoryDto, PerformerBioDto, PhashGenerationRequest, PhashGenerationResponse,
    PhashJobStatusResponse, TelegramHistoryResponseDto, VideoDto,
};
use crate::urlencoding;
use reqwest::blocking::Client;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ResolverError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("authorization rejected (HTTP {0})")]
    Auth(u16),
    #[error("not found (HTTP 404)")]
    NotFound,
    #[error("conflict / terminal job failure (HTTP 409)")]
    Conflict,
    #[error("status error (HTTP {0}): {1}")]
    Status(u16, String),
    #[error("api error: {0}")]
    Api(String),
}

impl ResolverError {
    pub fn is_retryable(&self) -> bool {
        match self {
            ResolverError::Http(e) => {
                // Transport failures worth another attempt are the ones that
                // never produced a response (connect, timeout, send) or an
                // explicit 429/5xx. Builder/decode/body failures are permanent
                // and must fail fast instead of burning the retry budget.
                if e.is_connect() || e.is_timeout() || e.is_request() {
                    return true;
                }
                if let Some(status) = e.status() {
                    status.as_u16() == 429 || status.is_server_error()
                } else {
                    false
                }
            }
            ResolverError::Status(code, _) => *code == 429 || *code >= 500,
            _ => false,
        }
    }

    /// True when the request may have reached the Resolver and changed state,
    /// so repeating it could start a second job: a rejected session, a missing
    /// route or resource, a conflict, every non-2xx status (including 401/403/
    /// 429/5xx) and any transport failure after the request was handed to the
    /// network (timeout, redirect, body/decode failure).
    ///
    /// Only a failed connection is *not* ambiguous: the Resolver never saw the
    /// request.
    pub fn is_ambiguous_result(&self) -> bool {
        !self.is_safe_to_resend()
    }

    /// True only for a failure that proves the Resolver did not receive the
    /// request: a connection that could not be established at all.
    pub fn is_safe_to_resend(&self) -> bool {
        match self {
            ResolverError::Http(e) => e.is_connect(),
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, ResolverError>;

// ---------------------------------------------------------------------------
// Resolver pHash endpoints
// ---------------------------------------------------------------------------

/// Which pHash route family a Resolver serves.
///
/// Backend 0.8.6 exposes the client pHash API under `/api/v1/video-phash/*`,
/// authenticated with the ordinary session token (`Authorization: Bearer`).
/// Older Resolvers only serve `/admin/api/v2/video-phash/*`, which this client
/// keeps as a fallback and only after the canonical route answered 404.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PhashApi {
    #[default]
    V1,
    LegacyAdminV2,
}

impl PhashApi {
    pub fn generate_path(self) -> &'static str {
        match self {
            PhashApi::V1 => "/api/v1/video-phash/generate",
            PhashApi::LegacyAdminV2 => "/admin/api/v2/video-phash/generate",
        }
    }

    pub fn job_path(self, job_id: &str) -> String {
        let prefix = match self {
            PhashApi::V1 => "/api/v1/video-phash/jobs/",
            PhashApi::LegacyAdminV2 => "/admin/api/v2/video-phash/jobs/",
        };
        format!("{prefix}{}", urlencoding(job_id.trim()))
    }

    pub fn thumbnail_path(self) -> &'static str {
        match self {
            PhashApi::V1 => "/api/v1/video-phash/thumbnail",
            PhashApi::LegacyAdminV2 => "/admin/api/v2/video-phash/thumbnail",
        }
    }
}

/// Where one pHash request goes and which headers it carries.
///
/// Kept separate from the send so the wire contract can be asserted without a
/// network: the canonical route carries exactly one credential header
/// (`Authorization: Bearer <client token>`), while the legacy alias carries the
/// client token twice because old Resolvers only read `X-Emby-Token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhashRequestPlan {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
}

/// Path of the pHash thumbnail route for a video id, without a host.
pub fn phash_thumbnail_path(api: PhashApi, video_id: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("video_id", video_id.trim())
        .finish();
    format!("{}?{query}", api.thumbnail_path())
}

/// Absolute pHash thumbnail URL on `base_url` for `video_id`.
pub fn phash_thumbnail_url(base_url: &str, video_id: &str, api: PhashApi) -> String {
    format!(
        "{}{}",
        base_url.trim_end_matches('/'),
        phash_thumbnail_path(api, video_id)
    )
}

fn phash_headers(token: &str, api: PhashApi) -> Vec<(&'static str, String)> {
    let mut headers = vec![("Authorization", format!("Bearer {}", token.trim()))];
    if api == PhashApi::LegacyAdminV2 {
        headers.push(("X-Emby-Token", token.trim().to_string()));
    }
    headers
}

pub fn phash_generate_plan(base_url: &str, token: &str, api: PhashApi) -> PhashRequestPlan {
    PhashRequestPlan {
        url: format!("{}{}", base_url.trim_end_matches('/'), api.generate_path()),
        headers: phash_headers(token, api),
    }
}

pub fn phash_job_plan(
    base_url: &str,
    token: &str,
    job_id: &str,
    api: PhashApi,
) -> PhashRequestPlan {
    PhashRequestPlan {
        url: format!("{}{}", base_url.trim_end_matches('/'), api.job_path(job_id)),
        headers: phash_headers(token, api),
    }
}

/// The pHash calls the coordinator needs. A trait so the polling and
/// submit-outcome rules can be exercised with a scripted transport instead of a
/// live Resolver.
pub trait PhashTransport: Send + Sync {
    fn generate_phash(
        &self,
        base_url: &str,
        token: &str,
        video_id: &str,
        duration_us: u64,
    ) -> Result<PhashGenerationResponse>;

    fn get_phash_job(
        &self,
        base_url: &str,
        token: &str,
        job_id: &str,
    ) -> Result<PhashJobStatusResponse>;
}

/// Which route family a Resolver host last answered on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RouteState {
    api: PhashApi,
    /// The route answered as a supported feature at least once, so a later 404
    /// means "this job/route is gone" instead of "this Resolver is older".
    confirmed: bool,
}

#[derive(Clone)]
pub struct ResolverClient {
    client: Client,
    phash_routes: Arc<Mutex<HashMap<String, RouteState>>>,
}

impl ResolverClient {
    pub fn new() -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();

        Self {
            client,
            phash_routes: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Whether a 404 on this route family may mean "the Resolver does not serve
    /// these routes at all" — the only case where the legacy prefix is tried.
    ///
    /// Once the canonical route has answered, a 404 means the *resource* is gone,
    /// not the route: falling back then would add a round trip that cannot
    /// succeed, and a thumbnail 404 must never reach this decision either, because
    /// artwork is fetched outside this client.
    fn not_found_may_mean_missing_route(route: RouteState) -> bool {
        route.api == PhashApi::V1 && !route.confirmed
    }

    fn route_for(&self, base_url: &str) -> RouteState {
        let key = base_url.trim_end_matches('/').to_string();
        self.phash_routes
            .lock()
            .ok()
            .and_then(|routes| routes.get(&key).copied())
            .unwrap_or(RouteState {
                api: PhashApi::V1,
                confirmed: false,
            })
    }

    fn remember_route(&self, base_url: &str, state: RouteState) {
        if let Ok(mut routes) = self.phash_routes.lock() {
            routes.insert(base_url.trim_end_matches('/').to_string(), state);
        }
    }

    /// Forgets which pHash route a Resolver host serves (a server upgrade may
    /// have added the canonical one).
    pub fn forget_phash_route(&self, base_url: &str) {
        if let Ok(mut routes) = self.phash_routes.lock() {
            routes.remove(base_url.trim_end_matches('/'));
        }
    }

    /// Thumbnail URLs to try, in order: the route family this Resolver answers
    /// on first, the other one as a fallback.
    pub fn phash_thumbnail_candidates(&self, base_url: &str, video_id: &str) -> Vec<String> {
        let primary = self.route_for(base_url).api;
        let (first, second) = match primary {
            PhashApi::V1 => (PhashApi::V1, PhashApi::LegacyAdminV2),
            PhashApi::LegacyAdminV2 => (PhashApi::LegacyAdminV2, PhashApi::V1),
        };
        let mut urls = vec![phash_thumbnail_url(base_url, video_id, first)];
        let secondary = phash_thumbnail_url(base_url, video_id, second);
        if secondary != urls[0] {
            urls.push(secondary);
        }
        urls
    }

    pub fn get_categories(&self, base_url: &str) -> Result<Vec<CategoryDto>> {
        let url = format!("{}/admin/api/categories", base_url.trim_end_matches('/'));
        let res: Vec<CategoryDto> = self.client.get(&url).send()?.error_for_status()?.json()?;
        Ok(res)
    }

    pub fn get_category_videos(
        &self,
        base_url: &str,
        channel_id: &str,
        page: usize,
        sort: &str,
        min_duration: Option<usize>,
    ) -> Result<Vec<VideoDto>> {
        let mut url = format!(
            "{}/admin/api/category/{}?page={page}&sort={}",
            base_url.trim_end_matches('/'),
            crate::urlencoding(channel_id),
            crate::urlencoding(sort),
        );
        if let Some(dur) = min_duration {
            url.push_str(&format!("&min_duration={dur}"));
        }
        let res: Vec<VideoDto> = self.client.get(&url).send()?.error_for_status()?.json()?;
        Ok(res)
    }

    pub fn get_channel_history(
        &self,
        base_url: &str,
        channel_id: &str,
        limit: usize,
        offset_id: Option<i64>,
    ) -> Result<TelegramHistoryResponseDto> {
        let mut url = format!(
            "{}/admin/api/telegram/history/{}?limit={limit}",
            base_url.trim_end_matches('/'),
            crate::urlencoding(channel_id),
        );
        if let Some(offset) = offset_id {
            url.push_str(&format!("&offset_id={offset}"));
        }
        let res: TelegramHistoryResponseDto =
            self.client.get(&url).send()?.error_for_status()?.json()?;
        Ok(res)
    }

    pub fn search(&self, base_url: &str, query: &str, provider: &str) -> Result<Vec<VideoDto>> {
        let url = format!(
            "{}/admin/api/search?q={}&provider={}",
            base_url.trim_end_matches('/'),
            urlencoding(query.trim()),
            urlencoding(provider.trim())
        );
        let res: Vec<VideoDto> = self.client.get(&url).send()?.error_for_status()?.json()?;
        Ok(res)
    }

    /// Like [`search`](Self::search), but overrides the client-wide 30 s
    /// timeout so a hanging Resolver cannot stall a search stage.
    pub fn search_with_timeout(
        &self,
        base_url: &str,
        query: &str,
        provider: &str,
        timeout: Duration,
    ) -> Result<Vec<VideoDto>> {
        let url = format!(
            "{}/admin/api/search?q={}&provider={}",
            base_url.trim_end_matches('/'),
            urlencoding(query.trim()),
            urlencoding(provider.trim())
        );
        let res: Vec<VideoDto> = self
            .client
            .get(&url)
            .timeout(timeout)
            .send()?
            .error_for_status()?
            .json()?;
        Ok(res)
    }

    pub fn get_performer_bio(&self, base_url: &str, name: &str) -> Result<PerformerBioDto> {
        let url = format!(
            "{}/admin/api/performer-bio?name={}",
            base_url.trim_end_matches('/'),
            urlencoding(name.trim())
        );
        let res: PerformerBioDto = self.client.get(&url).send()?.error_for_status()?.json()?;
        Ok(res)
    }

    pub fn generate_phash(
        &self,
        base_url: &str,
        token: &str,
        video_id: &str,
        duration_us: u64,
    ) -> Result<PhashGenerationResponse> {
        let route = self.route_for(base_url);
        match self.post_generation(base_url, token, video_id, duration_us, route.api) {
            // A Resolver without the canonical route answers 404 before the
            // request has any effect, so the legacy alias is tried once and the
            // choice is remembered for this host.
            Err(ResolverError::NotFound) if Self::not_found_may_mean_missing_route(route) => {
                let response = self.post_generation(
                    base_url,
                    token,
                    video_id,
                    duration_us,
                    PhashApi::LegacyAdminV2,
                );
                if response.is_ok() {
                    self.remember_route(
                        base_url,
                        RouteState {
                            api: PhashApi::LegacyAdminV2,
                            confirmed: true,
                        },
                    );
                }
                response
            }
            Ok(response) => {
                self.remember_route(
                    base_url,
                    RouteState {
                        api: route.api,
                        confirmed: true,
                    },
                );
                Ok(response)
            }
            Err(error) => Err(error),
        }
    }

    fn post_generation(
        &self,
        base_url: &str,
        token: &str,
        video_id: &str,
        duration_us: u64,
        api: PhashApi,
    ) -> Result<PhashGenerationResponse> {
        let plan = phash_generate_plan(base_url, token, api);
        let req_body = PhashGenerationRequest {
            video_id: video_id.to_string(),
            duration_us,
        };
        let mut request = self
            .client
            .post(&plan.url)
            .header("Content-Type", "application/json");
        for (name, value) in &plan.headers {
            request = request.header(*name, value);
        }
        let response = request.json(&req_body).send()?;
        let status = response.status();
        let code = status.as_u16();

        if code == 401 || code == 403 {
            return Err(ResolverError::Auth(code));
        }
        if code == 404 {
            return Err(ResolverError::NotFound);
        }
        if code == 409 {
            return Err(ResolverError::Conflict);
        }
        if !status.is_success() {
            let body_text = response.text().unwrap_or_default();
            return Err(ResolverError::Status(code, body_text));
        }

        let gen_resp: PhashGenerationResponse = response.json()?;
        Ok(gen_resp)
    }

    pub fn get_phash_job(
        &self,
        base_url: &str,
        token: &str,
        job_id: &str,
    ) -> Result<PhashJobStatusResponse> {
        let route = self.route_for(base_url);
        match self.get_job(base_url, token, job_id, route.api) {
            // Only an *unconfirmed* route may fall back: once the canonical
            // route has answered, a 404 means this job is gone and asking the
            // legacy alias for it would only add a second round trip.
            Err(ResolverError::NotFound) if Self::not_found_may_mean_missing_route(route) => {
                let response = self.get_job(base_url, token, job_id, PhashApi::LegacyAdminV2);
                if response.is_ok() {
                    self.remember_route(
                        base_url,
                        RouteState {
                            api: PhashApi::LegacyAdminV2,
                            confirmed: true,
                        },
                    );
                }
                response
            }
            Ok(response) => {
                self.remember_route(
                    base_url,
                    RouteState {
                        api: route.api,
                        confirmed: true,
                    },
                );
                Ok(response)
            }
            Err(error) => Err(error),
        }
    }

    fn get_job(
        &self,
        base_url: &str,
        token: &str,
        job_id: &str,
        api: PhashApi,
    ) -> Result<PhashJobStatusResponse> {
        let plan = phash_job_plan(base_url, token, job_id, api);
        let mut request = self.client.get(&plan.url);
        for (name, value) in &plan.headers {
            request = request.header(*name, value);
        }
        let response = request.send()?;

        let status = response.status();
        let code = status.as_u16();

        if code == 401 || code == 403 {
            return Err(ResolverError::Auth(code));
        }
        if code == 404 {
            return Err(ResolverError::NotFound);
        }
        if code == 409 {
            return Err(ResolverError::Conflict);
        }
        if !status.is_success() {
            let body_text = response.text().unwrap_or_default();
            return Err(ResolverError::Status(code, body_text));
        }

        let job_resp: PhashJobStatusResponse = response.json()?;
        Ok(job_resp)
    }

    pub fn get_video_variants(
        &self,
        base_url: &str,
        provider_or_id: &str,
    ) -> Result<crate::models::VideoVariantsResponseDto> {
        let ref_id = format!("telegram:{}", crate::canonical_telegram_ref(provider_or_id));
        let url = format!(
            "{}/admin/play/{ref_id}/variants",
            base_url.trim_end_matches('/')
        );
        let response = self.client.get(&url).send()?;
        let status = response.status();
        let code = status.as_u16();

        if code == 401 || code == 403 {
            return Err(ResolverError::Auth(code));
        }
        if code == 404 {
            return Err(ResolverError::NotFound);
        }
        if !status.is_success() {
            let body_text = response.text().unwrap_or_default();
            return Err(ResolverError::Status(code, body_text));
        }

        let resp: crate::models::VideoVariantsResponseDto = response.json()?;
        Ok(resp)
    }

    pub fn stream_url(base_url: &str, provider_or_id: &str) -> String {
        Self::stream_url_with_variant(base_url, provider_or_id, None)
    }

    pub fn stream_url_with_variant(
        base_url: &str,
        provider_or_id: &str,
        variant: Option<&str>,
    ) -> String {
        let ref_id = format!("telegram:{}", crate::canonical_telegram_ref(provider_or_id));
        let variant_query = match variant {
            Some(v) if !v.is_empty() && v != "original" => {
                format!("&variant={}", urlencoding(v))
            }
            _ => String::new(),
        };
        format!(
            "{}/admin/play/{ref_id}/stream?mode=proxy{variant_query}",
            base_url.trim_end_matches('/')
        )
    }
}

impl Default for ResolverClient {
    fn default() -> Self {
        Self::new()
    }
}

impl PhashTransport for ResolverClient {
    fn generate_phash(
        &self,
        base_url: &str,
        token: &str,
        video_id: &str,
        duration_us: u64,
    ) -> Result<PhashGenerationResponse> {
        ResolverClient::generate_phash(self, base_url, token, video_id, duration_us)
    }

    fn get_phash_job(
        &self,
        base_url: &str,
        token: &str,
        job_id: &str,
    ) -> Result<PhashJobStatusResponse> {
        ResolverClient::get_phash_job(self, base_url, token, job_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolver_stream_url_never_doubles_the_telegram_prefix() {
        let base = "http://resolver.local:8080/";
        for spelling in [
            "-1001618765010:315:5377541844798282037",
            "telegram:-1001618765010:315:5377541844798282037",
            "telegram:telegram:-1001618765010:315:5377541844798282037",
        ] {
            assert_eq!(
                ResolverClient::stream_url(base, spelling),
                "http://resolver.local:8080/admin/play/telegram:-1001618765010:315:5377541844798282037/stream?mode=proxy",
                "spelling {spelling:?}"
            );
        }
    }

    #[test]
    fn parses_resolver_category_dto() {
        let json = r#"[
            {"id": "c1", "title": "Category 1", "slug": "cat-1", "url": "http://resolver/c1"},
            {"id": "c2", "title": "Category 2"}
        ]"#;
        let cats: Vec<CategoryDto> = serde_json::from_str(json).unwrap();
        assert_eq!(cats.len(), 2);
        assert_eq!(cats[0].title, "Category 1");
        assert_eq!(cats[1].slug, None);
    }

    #[test]
    fn parses_resolver_telegram_history() {
        let json = r#"{
            "videos": [
                {
                    "id": "v1",
                    "provider": "telegram",
                    "provider_video_id": "1001",
                    "title": "Video 1",
                    "duration": 450.5,
                    "thumbnail": "http://thumb/1.jpg"
                }
            ],
            "next_offset_id": 1002,
            "message_count": 1,
            "has_more": true
        }"#;
        let hist: TelegramHistoryResponseDto = serde_json::from_str(json).unwrap();
        assert_eq!(hist.videos.len(), 1);
        assert_eq!(hist.videos[0].title, "Video 1");
        assert_eq!(hist.next_offset_id, Some(1002));
        assert!(hist.has_more);
    }

    #[test]
    fn parses_phash_generation_response() {
        let json_queued = r#"{
            "ok": true,
            "job_id": "job_12345",
            "state": "queued",
            "already_computed": false,
            "thumbnail_ready": false
        }"#;
        let resp: PhashGenerationResponse = serde_json::from_str(json_queued).unwrap();
        assert!(resp.ok);
        assert_eq!(resp.job_id.as_deref(), Some("job_12345"));
        assert_eq!(resp.state.as_deref(), Some("queued"));
        assert!(!resp.already_computed);

        let json_done = r#"{
            "ok": true,
            "job_id": null,
            "state": "done",
            "already_computed": true
        }"#;
        let resp_done: PhashGenerationResponse = serde_json::from_str(json_done).unwrap();
        assert!(resp_done.ok);
        assert!(resp_done.already_computed);
    }

    #[test]
    fn parses_phash_job_status_response() {
        let json_status = r#"{
            "ok": true,
            "job": {
                "id": "job_12345",
                "video_id": "telegram:-100123:456:789",
                "state": "processing",
                "decoder_profile": "resolver-ffmpeg-stash-v2",
                "thumbnail_ready": false
            }
        }"#;
        let resp: PhashJobStatusResponse = serde_json::from_str(json_status).unwrap();
        assert!(resp.ok);
        let job = resp.job.expect("job exists");
        assert_eq!(job.id, "job_12345");
        assert_eq!(job.video_id, "telegram:-100123:456:789");
        assert_eq!(job.state, "processing");
        assert_eq!(
            job.decoder_profile.as_deref(),
            Some("resolver-ffmpeg-stash-v2")
        );
    }

    #[test]
    fn resolver_error_retryability() {
        assert!(ResolverError::Status(429, "Too Many Requests".into()).is_retryable());
        assert!(ResolverError::Status(500, "Internal Server Error".into()).is_retryable());
        assert!(ResolverError::Status(503, "Service Unavailable".into()).is_retryable());
        assert!(!ResolverError::Status(400, "Bad Request".into()).is_retryable());
        assert!(!ResolverError::Auth(401).is_retryable());
        assert!(!ResolverError::Auth(403).is_retryable());
        assert!(!ResolverError::NotFound.is_retryable());
        assert!(!ResolverError::Conflict.is_retryable());
    }

    #[test]
    fn stream_url_formatting_with_and_without_variant() {
        let base = "http://example.com/resolver";
        let default_url = ResolverClient::stream_url(base, "-100123:456:789");
        assert_eq!(
            default_url,
            "http://example.com/resolver/admin/play/telegram:-100123:456:789/stream?mode=proxy"
        );

        let orig_url =
            ResolverClient::stream_url_with_variant(base, "-100123:456:789", Some("original"));
        assert_eq!(
            orig_url,
            "http://example.com/resolver/admin/play/telegram:-100123:456:789/stream?mode=proxy"
        );

        let alt_url = ResolverClient::stream_url_with_variant(
            base,
            "telegram:-100123:456:789",
            Some("alt_5002"),
        );
        assert_eq!(
            alt_url,
            "http://example.com/resolver/admin/play/telegram:-100123:456:789/stream?mode=proxy&variant=alt_5002"
        );
    }

    #[test]
    fn phash_generate_plan_uses_client_bearer_on_the_canonical_route() {
        let plan = phash_generate_plan("http://resolver.local:8080/", "client-token", PhashApi::V1);
        assert_eq!(
            plan.url,
            "http://resolver.local:8080/api/v1/video-phash/generate"
        );
        assert_eq!(
            plan.headers,
            vec![("Authorization", "Bearer client-token".to_string())]
        );
        // The backend 0.8.6 route reads only the client session, so the legacy
        // header must not be sent there at all.
        assert!(
            plan.headers
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("x-emby-token"))
        );
    }

    #[test]
    fn phash_job_and_thumbnail_paths_follow_the_route_family() {
        assert_eq!(
            phash_job_plan("http://r", "t", "job 1", PhashApi::V1).url,
            "http://r/api/v1/video-phash/jobs/job%201"
        );
        assert_eq!(
            phash_job_plan("http://r", "t", "job1", PhashApi::LegacyAdminV2).url,
            "http://r/admin/api/v2/video-phash/jobs/job1"
        );
        assert_eq!(
            phash_thumbnail_path(PhashApi::V1, "telegram:-1:2:3"),
            "/api/v1/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3"
        );
        assert_eq!(
            phash_thumbnail_url("http://r/", "telegram:-1:2:3", PhashApi::LegacyAdminV2),
            "http://r/admin/api/v2/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3"
        );
    }

    #[test]
    fn legacy_plan_repeats_the_client_token_for_old_resolvers_only() {
        let plan = phash_generate_plan("http://r", "tok", PhashApi::LegacyAdminV2);
        assert!(
            plan.headers
                .contains(&("Authorization", "Bearer tok".into()))
        );
        assert!(plan.headers.contains(&("X-Emby-Token", "tok".into())));
    }

    #[test]
    fn thumbnail_candidates_prefer_the_canonical_route() {
        let client = ResolverClient::new();
        let candidates = client.phash_thumbnail_candidates("http://r", "telegram:-1:2:3");
        assert_eq!(
            candidates,
            vec![
                "http://r/api/v1/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3".to_string(),
                "http://r/admin/api/v2/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3"
                    .to_string(),
            ]
        );
        assert_eq!(client.route_for("http://r").api, PhashApi::V1);
        assert!(!client.route_for("http://r").confirmed);

        client.remember_route(
            "http://r/",
            RouteState {
                api: PhashApi::LegacyAdminV2,
                confirmed: true,
            },
        );
        assert_eq!(
            client.route_for("http://r").api,
            PhashApi::LegacyAdminV2,
            "the remembered route is keyed without the trailing slash"
        );
        let legacy_first = client.phash_thumbnail_candidates("http://r", "telegram:-1:2:3");
        assert!(legacy_first[0].starts_with("http://r/admin/api/v2/video-phash/thumbnail"));

        client.forget_phash_route("http://r");
        assert_eq!(client.route_for("http://r").api, PhashApi::V1);
    }

    #[test]
    fn a_missing_thumbnail_does_not_change_the_phash_route_family() {
        let client = ResolverClient::new();
        let video = "telegram:-100:1:1";

        // The artwork layer asks for the canonical URL first…
        let candidates = client.phash_thumbnail_candidates("http://r", video);
        assert!(candidates[0].starts_with("http://r/api/v1/video-phash/thumbnail"));
        // …and, when that one answers 404, rewrites *this request only*. That is a
        // pure URL transformation in the image fetch; it never reaches the route
        // memory that the generate/jobs calls read.
        let legacy = candidates[0].replacen(
            "/api/v1/video-phash/thumbnail",
            "/admin/api/v2/video-phash/thumbnail",
            1,
        );
        assert!(legacy.starts_with("http://r/admin/api/v2/video-phash/thumbnail"));

        let route = client.route_for("http://r");
        assert_eq!(route.api, PhashApi::V1);
        assert!(
            !route.confirmed,
            "a missing frame says nothing about the job routes"
        );
        let plan = phash_generate_plan("http://r", "client-token", route.api);
        assert_eq!(plan.url, "http://r/api/v1/video-phash/generate");
        assert_eq!(
            plan.headers,
            vec![("Authorization", "Bearer client-token".to_string())]
        );
    }

    #[test]
    fn only_an_unconfirmed_canonical_route_may_fall_back_to_the_legacy_prefix() {
        // A 404 from an unconfirmed canonical route is how an older Resolver says
        // "this route family does not exist here".
        assert!(ResolverClient::not_found_may_mean_missing_route(
            RouteState {
                api: PhashApi::V1,
                confirmed: false,
            }
        ));
        // Once the canonical route has answered, 404 means the job/route is gone:
        // asking the legacy prefix for it cannot help and only adds traffic.
        assert!(!ResolverClient::not_found_may_mean_missing_route(
            RouteState {
                api: PhashApi::V1,
                confirmed: true,
            }
        ));
        // Already on the legacy alias: nothing left to fall back to.
        assert!(!ResolverClient::not_found_may_mean_missing_route(
            RouteState {
                api: PhashApi::LegacyAdminV2,
                confirmed: false,
            }
        ));
    }

    #[test]
    fn rejected_and_unsure_results_are_never_resent() {
        for error in [
            ResolverError::Auth(401),
            ResolverError::Auth(403),
            ResolverError::NotFound,
            ResolverError::Conflict,
            ResolverError::Status(429, "slow down".into()),
            ResolverError::Status(503, "later".into()),
        ] {
            assert!(error.is_ambiguous_result(), "{error:?}");
            assert!(!error.is_safe_to_resend(), "{error:?}");
        }
    }
}
