//! Catalog videos, channels, detail endpoints and similar videos.

use super::*;
use crate::urlencoding;

impl AdultHubClient {
    /// Queries `GET /api/v1/catalog/videos` with pagination, sort, and search filters.
    pub fn get_catalog_videos(
        &self,
        query: &CatalogVideosQuery,
    ) -> Result<PaginatedVideosResponse> {
        let mut url = self.build_url("/api/v1/catalog/videos")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(off) = query.offset {
                pairs.append_pair("offset", &off.to_string());
            }
            if let Some(lim) = query.limit {
                pairs.append_pair("limit", &lim.to_string());
            }
            if let Some(sort) = query.sort {
                pairs.append_pair("sort", sort);
            }
            if let Some(direction) = query.direction {
                pairs.append_pair("direction", direction);
            }
            if let Some(ch) = query.channel_id {
                pairs.append_pair("channel_id", ch);
            }
            if let Some(q) = query.q {
                pairs.append_pair("q", q);
            }
            if let Some(cat) = query.category {
                pairs.append_pair("category", cat);
            }
            if let Some(tag) = query.tag {
                pairs.append_pair("tag", tag);
            }
            if let Some(stu) = query.studio {
                pairs.append_pair("studio", stu);
            }
            if let Some(perf) = query.performer {
                pairs.append_pair("performer", perf);
            }
            if let Some(pid) = query.performer_id {
                pairs.append_pair("performer_id", pid);
            }
            if let Some(min_dur) = query.min_duration {
                pairs.append_pair("min_duration", &min_dur.to_string());
            }
            if let Some(max_dur) = query.max_duration {
                pairs.append_pair("max_duration", &max_dur.to_string());
            }
            if let Some(is_fav) = query.is_favorite {
                pairs.append_pair("is_favorite", &is_fav.to_string());
            }
            if let Some(quality) = query.quality {
                pairs.append_pair("quality", quality);
            }
            // 0.8.0 filters, appended last so the older wire shape of
            // unchanged queries stays byte-identical.
            if let Some(watched) = query.watched_only {
                pairs.append_pair("watched_only", &watched.to_string());
            }
            if let Some(unwatched) = query.unwatched_only {
                pairs.append_pair("unwatched_only", &unwatched.to_string());
            }
            if let Some(year) = query.year {
                pairs.append_pair("year", &year.to_string());
            }
            if let Some(min_height) = query.min_height {
                pairs.append_pair("min_height", &min_height.to_string());
            }
            if let Some(recent_days) = query.recent_days {
                pairs.append_pair("recent_days", &recent_days.to_string());
            }
            if let Some(seed) = query.seed.map(str::trim).filter(|s| !s.is_empty()) {
                // The seed is opaque to the client and bounded to 64 chars by
                // the server; truncate here rather than let a long local value
                // turn into a 400 the user cannot fix.
                pairs.append_pair("seed", &seed.chars().take(64).collect::<String>());
            }
            if query.refresh {
                pairs.append_pair("refresh", "true");
            }
        }

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/discover` for the curated home rows.
    ///
    /// `limit_per_section` is clamped to the documented 4–24 range. `seed`
    /// continues an existing shuffle sequence and `refresh` asks for a new one;
    /// when both are given the server treats `refresh` as authoritative, so the
    /// client never sends both.
    pub fn get_catalog_discover(
        &self,
        limit_per_section: u8,
        seed: Option<&str>,
        refresh: bool,
    ) -> Result<DiscoveryResponse> {
        let mut url = self.build_url("/api/v1/catalog/discover")?;
        {
            let mut pairs = url.query_pairs_mut();
            let limit = limit_per_section.clamp(4, 24);
            pairs.append_pair("limit_per_section", &limit.to_string());
            if !refresh {
                if let Some(seed) = seed.map(str::trim).filter(|s| !s.is_empty()) {
                    pairs.append_pair("seed", &seed.chars().take(64).collect::<String>());
                }
            }
            if refresh {
                pairs.append_pair("refresh", "true");
            }
        }

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/videos` with pagination, sort, and search filters.
    pub fn get_videos(&self, query: &CatalogVideosQuery) -> Result<PaginatedVideosResponse> {
        self.get_catalog_videos(query)
    }

    /// Returns server-ranked recommendations for a catalog video.
    pub fn get_similar_videos(
        &self,
        video_id: &str,
        limit: usize,
    ) -> Result<SimilarVideosResponse> {
        let endpoint = format!("/api/v1/catalog/videos/{}/similar", urlencoding(video_id));
        let mut url = self.build_url(&endpoint)?;
        url.query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/videos/{video_id}` for video detail.
    pub fn get_catalog_video_detail(&self, video_id: &str) -> Result<CatalogVideoItem> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/catalog/videos/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/channels` for registered Telegram source channels.
    pub fn get_catalog_channels(
        &self,
        query: &CatalogChannelsQuery,
    ) -> Result<PaginatedChannelsResponse> {
        let mut url = self.build_url("/api/v1/catalog/channels")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(off) = query.offset {
                pairs.append_pair("offset", &off.to_string());
            }
            if let Some(lim) = query.limit {
                pairs.append_pair("limit", &lim.to_string());
            }
            if let Some(sort) = query.sort {
                pairs.append_pair("sort", sort);
            }
        }

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/channels/{channel_id}` for channel detail and video counts.
    pub fn get_catalog_channel_detail(&self, channel_id: &str) -> Result<CatalogChannelItem> {
        let clean_id = channel_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl(
                "channel_id cannot be empty".into(),
            ));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/catalog/channels/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        self.get_json_with_retry(url, true)
    }
}
