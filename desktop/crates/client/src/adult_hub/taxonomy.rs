//! Categories, studios, tags and performers.

use super::*;
use crate::urlencoding;

impl AdultHubClient {
    /// Queries `GET /api/v1/catalog/categories` with pagination and optional search filter.
    pub fn get_categories(&self, query: &CatalogTaxonomyQuery) -> Result<TaxonomyListResponse> {
        let mut url = self.build_url("/api/v1/catalog/categories")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(off) = query.offset {
                pairs.append_pair("offset", &off.to_string());
            }
            if let Some(lim) = query.limit {
                pairs.append_pair("limit", &lim.to_string());
            }
            if let Some(q) = query.q {
                pairs.append_pair("q", q);
            }
        }

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/studios` with pagination and optional search filter.
    pub fn get_studios(&self, query: &CatalogTaxonomyQuery) -> Result<TaxonomyListResponse> {
        let mut url = self.build_url("/api/v1/catalog/studios")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(off) = query.offset {
                pairs.append_pair("offset", &off.to_string());
            }
            if let Some(lim) = query.limit {
                pairs.append_pair("limit", &lim.to_string());
            }
            if let Some(q) = query.q {
                pairs.append_pair("q", q);
            }
        }

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/tags` with pagination and optional search filter.
    pub fn get_tags(&self, query: &CatalogTaxonomyQuery) -> Result<TaxonomyListResponse> {
        let mut url = self.build_url("/api/v1/catalog/tags")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(off) = query.offset {
                pairs.append_pair("offset", &off.to_string());
            }
            if let Some(lim) = query.limit {
                pairs.append_pair("limit", &lim.to_string());
            }
            if let Some(q) = query.q {
                pairs.append_pair("q", q);
            }
        }

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/performers` with pagination, filters, and sort.
    pub fn get_performers(
        &self,
        query: &CatalogPerformersQuery,
    ) -> Result<PaginatedPerformersResponse> {
        let mut url = self.build_url("/api/v1/catalog/performers")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(off) = query.offset {
                pairs.append_pair("offset", &off.to_string());
            }
            if let Some(lim) = query.limit {
                pairs.append_pair("limit", &lim.to_string());
            }
            if let Some(q) = query.q {
                pairs.append_pair("q", q);
            }
            if let Some(letter) = query.letter {
                pairs.append_pair("letter", letter);
            }
            if let Some(photo_only) = query.photo_only {
                pairs.append_pair("photo_only", &photo_only.to_string());
            }
            if let Some(sort) = query.sort {
                pairs.append_pair("sort", sort);
            }
            if let Some(direction) = query.direction {
                pairs.append_pair("direction", direction);
            }
        }

        self.get_json_with_retry(url, true)
    }

    /// Queries `GET /api/v1/catalog/performers/{performer_id}` for performer biographical details.
    pub fn get_performer_detail(&self, performer_id: &str) -> Result<PerformerDetailDto> {
        let clean_id = performer_id.trim();
        if clean_id.is_empty() {
            return Err(AdultHubError::InvalidUrl(
                "performer_id cannot be empty".into(),
            ));
        }

        let encoded_id = urlencoding(clean_id);
        let endpoint = format!("/api/v1/catalog/performers/{encoded_id}");
        let url = self.build_url(&endpoint)?;

        self.get_json_with_retry(url, true)
    }

    /// Alias for `get_performer_detail`.
    pub fn get_performer(&self, performer_id: &str) -> Result<PerformerDetailDto> {
        self.get_performer_detail(performer_id)
    }
}
