//! Watch progress and favourites.

use super::*;
use crate::urlencoding;

impl AdultHubClient {
    /// Fetches authenticated owner-scoped watch progress for a video.
    ///
    /// Resolves canonical duplicate aliases and returns `Ok(Some(dto))` if recorded,
    /// or `Ok(None)` if no progress exists (HTTP 404).
    pub fn get_watch_progress(&self, video_id: &str) -> Result<Option<WatchProgressDto>> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/user/watch/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        let req = self.attach_auth(self.client.get(url));
        let res = req.send()?;
        let status = res.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let dto: WatchProgressDto = self.handle_response(res, None)?;
        Ok(Some(dto))
    }

    /// Alias for `get_watch_progress`.
    pub fn get_progress(&self, video_id: &str) -> Result<Option<WatchProgressDto>> {
        self.get_watch_progress(video_id)
    }

    /// Upserts authenticated owner-scoped watch progress for a video.
    ///
    /// Revalidates input bounds and resolves canonical keeper ID on duplicate aliases before upsert.
    pub fn put_watch_progress(
        &self,
        video_id: &str,
        request: &WatchProgressUpsertRequest,
    ) -> Result<WatchProgressUpsertResponse> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/user/watch/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        let req = self.attach_auth(self.client.put(url).json(request));
        let res = req.send()?;
        self.handle_response(res, None)
    }

    /// Alias for `put_watch_progress`.
    pub fn put_progress(
        &self,
        video_id: &str,
        request: &WatchProgressUpsertRequest,
    ) -> Result<WatchProgressUpsertResponse> {
        self.put_watch_progress(video_id, request)
    }

    /// Deletes watch progress for a video and any active duplicate aliases.
    pub fn delete_watch_progress(&self, video_id: &str) -> Result<bool> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/user/watch/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        let req = self.attach_auth(self.client.delete(url));
        let res = req.send()?;
        let resp: WatchProgressDeleteResponse = self.handle_response(res, None)?;
        Ok(resp.deleted)
    }

    /// Checks if a video is favorited by the authenticated user (`GET /api/v1/user/favorites/{video_id}`).
    pub fn get_favorite_status(&self, video_id: &str) -> Result<FavoriteStatusResponse> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/user/favorites/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        self.get_json_with_retry(url, true)
    }

    /// Adds a video to authenticated user favorites (`PUT /api/v1/user/favorites/{video_id}`).
    pub fn add_favorite(&self, video_id: &str) -> Result<FavoriteStatusResponse> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/user/favorites/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        let req = self.attach_auth(self.client.put(url));
        let res = req.send()?;
        self.handle_response(res, None)
    }

    /// Removes a video and active duplicate aliases from authenticated user favorites (`DELETE /api/v1/user/favorites/{video_id}`).
    pub fn remove_favorite(&self, video_id: &str) -> Result<FavoriteStatusResponse> {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl("video_id cannot be empty".into()));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/user/favorites/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        let req = self.attach_auth(self.client.delete(url));
        let res = req.send()?;
        self.handle_response(res, None)
    }

    /// Lists authenticated user favorites with deterministic pagination (`GET /api/v1/user/favorites`).
    pub fn get_favorites(
        &self,
        offset: Option<u64>,
        limit: Option<u64>,
        sort: Option<&str>,
        direction: Option<&str>,
    ) -> Result<FavoritesResponse> {
        let mut url = self.build_url("/api/v1/user/favorites")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(off) = offset {
                pairs.append_pair("offset", &off.to_string());
            }
            if let Some(lim) = limit {
                pairs.append_pair("limit", &lim.to_string());
            }
            if let Some(s) = sort {
                pairs.append_pair("sort", s);
            }
            if let Some(d) = direction {
                pairs.append_pair("direction", d);
            }
        }

        self.get_json_with_retry(url, true)
    }
}
