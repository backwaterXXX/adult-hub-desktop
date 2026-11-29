//! Artwork URL construction and image byte downloads.

use super::*;
use crate::urlencoding;
use url::Url;

impl AdultHubClient {
    /// Resolves artwork or media paths against the client's origin with single-origin enforcement.
    pub fn resolve_artwork_url(&self, path_or_url: &str) -> Result<String> {
        let trimmed = path_or_url.trim();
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

    /// Return the resolved artwork URL for a video and kind (poster, backdrop, thumb, primary).
    pub fn get_video_artwork_url(&self, video_id: &str, kind: &str) -> Result<String> {
        let clean_kind = kind.trim();
        if !matches!(clean_kind, "poster" | "backdrop" | "thumb" | "primary") {
            return Err(AdultHubError::InvalidUrl(format!(
                "unsupported artwork kind: {kind}"
            )));
        }
        let enc_id = urlencoding(video_id);
        let path = format!("/api/v1/artwork/video/{enc_id}/{clean_kind}");
        self.resolve_artwork_url(&path)
    }

    /// Return the resolved artwork URL for a performer.
    pub fn get_performer_artwork_url(&self, performer_id: &str) -> Result<String> {
        let enc_id = urlencoding(performer_id);
        let path = format!("/api/v1/artwork/performer/{enc_id}");
        self.resolve_artwork_url(&path)
    }

    /// Return the resolved artwork URL for a channel.
    pub fn get_channel_artwork_url(&self, channel_id: &str) -> Result<String> {
        let enc_id = urlencoding(channel_id);
        let path = format!("/api/v1/artwork/channel/{enc_id}");
        self.resolve_artwork_url(&path)
    }

    /// Fetch binary image bytes for artwork, strictly authenticating with bearer token.
    pub fn get_artwork_bytes(&self, path_or_url: &str) -> Result<Vec<u8>> {
        let url = self.resolve_artwork_url(path_or_url)?;
        let mut req = self.client.get(&url);
        req = self.attach_auth(req);
        let mut res = req.send().map_err(AdultHubError::Http)?;
        let status = res.status();
        let status_code = status.as_u16();
        if status.is_success() {
            const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
            return Self::read_bounded_bytes(&mut res, MAX_IMAGE_BYTES);
        }
        const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
        let err_text = Self::read_error_body_lossy(&mut res, MAX_ERROR_BODY_BYTES)?;
        let detail = Self::extract_error_detail(status_code, &err_text);
        match status_code {
            401 | 403 => Err(AdultHubError::Unauthorized {
                status: status_code,
                message: detail,
            }),
            404 => Err(AdultHubError::NotFound(detail)),
            429 => Err(AdultHubError::RateLimited(detail)),
            _ => Err(AdultHubError::Api {
                status: status_code,
                message: detail,
                code: None,
            }),
        }
    }
}
