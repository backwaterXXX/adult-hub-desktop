//! Playback descriptors, stream path resolution and range-capable requests.

use super::*;
use crate::urlencoding;
use reqwest::header::RANGE;
use url::Url;

impl AdultHubClient {
    /// Queries `GET /api/v1/playback/capabilities` for playback engine streaming capabilities.
    pub fn get_playback_capabilities(&self) -> Result<PlaybackCapabilities> {
        let url = self.build_url("/api/v1/playback/capabilities")?;
        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/playback/renditions/{video_id}` for playback descriptor and safe rendition choices.
    pub fn get_playback_descriptor(&self, video_id: &str) -> Result<PlaybackDescriptorDto> {
        self.get_playback_descriptor_with_sources(video_id, false)
    }

    pub fn get_playback_descriptor_with_sources(
        &self,
        video_id: &str,
        include_sources: bool,
    ) -> Result<PlaybackDescriptorDto> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }
        let encoded_id = urlencoding(clean_id);
        let endpoint = format!(
            "/api/v1/playback/renditions/{encoded_id}{}",
            if include_sources {
                "?include_sources=1"
            } else {
                ""
            }
        );
        let url = self.build_url(&endpoint)?;
        self.get_json_with_retry(url, true)
    }

    /// Fires `POST /api/v1/playback/prewarm/{video_id}` so the resolver warms
    /// the Telegram resolve chain while the user is still deciding whether to
    /// play. Fire-and-forget by design: callers log failures instead of
    /// surfacing them, and the endpoint is deduped server-side.
    pub fn prewarm_playback_stream(&self, video_id: &str) -> Result<()> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }
        let endpoint = format!("/api/v1/playback/prewarm/{}", urlencoding(clean_id));
        let response = self
            .attach_auth(self.client.post(self.build_url(&endpoint)?))
            .timeout(Duration::from_secs(8))
            .send()?;
        self.handle_response::<serde_json::Value>(response, None)?;
        Ok(())
    }

    /// Resolves and validates a stream path or absolute stream URL strictly enforcing single-origin policy.
    ///
    /// Rejects empty or whitespace paths with `AdultHubError::InvalidUrl`.
    /// Rejects cross-origin absolute stream URLs with `AdultHubError::OriginMismatch`.
    /// Same-origin relative paths (`/api/v1/playback/stream/...`) or same-origin absolute URLs
    /// resolve to a valid normalized string URL.
    pub fn resolve_stream_url(&self, stream_path_or_url: &str) -> Result<String> {
        let trimmed = stream_path_or_url.trim();
        if trimmed.is_empty() {
            return Err(AdultHubError::InvalidUrl(
                "stream path cannot be empty".into(),
            ));
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let parsed =
                Url::parse(trimmed).map_err(|e| AdultHubError::InvalidUrl(e.to_string()))?;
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
            return Ok(parsed.to_string());
        }

        let url = self.build_url(trimmed)?;
        Ok(url.to_string())
    }

    /// Builds a GET streaming request for a validated same-origin stream path or URL.
    ///
    /// Uses the dedicated `stream_client` (unbounded stream duration, bounded connect timeout).
    /// Strictly rejects cross-origin URLs and attaches bearer authorization and optional range headers.
    pub fn build_stream_request(
        &self,
        stream_path_or_url: &str,
        range_header: Option<&str>,
    ) -> Result<RequestBuilder> {
        let validated_url = self.resolve_stream_url(stream_path_or_url)?;
        let mut builder = self.stream_client.get(&validated_url);
        builder = self.attach_auth(builder);
        if let Some(range) = range_header {
            let trimmed = range.trim();
            if !trimmed.is_empty() {
                builder = builder.header(RANGE, trimmed);
            }
        }
        Ok(builder)
    }

    /// Builds a HEAD streaming request for a validated same-origin stream path or URL.
    ///
    /// Uses the dedicated `stream_client` (unbounded stream duration, bounded connect timeout).
    /// Strictly rejects cross-origin URLs and attaches bearer authorization and optional range headers.
    pub fn build_head_stream_request(
        &self,
        stream_path_or_url: &str,
        range_header: Option<&str>,
    ) -> Result<RequestBuilder> {
        let validated_url = self.resolve_stream_url(stream_path_or_url)?;
        let mut builder = self.stream_client.head(&validated_url);
        builder = self.attach_auth(builder);
        if let Some(range) = range_header {
            let trimmed = range.trim();
            if !trimmed.is_empty() {
                builder = builder.header(RANGE, trimmed);
            }
        }
        Ok(builder)
    }
}
