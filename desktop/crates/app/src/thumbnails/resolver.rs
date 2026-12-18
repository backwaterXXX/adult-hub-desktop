//! Resolver origin, auth token scope and thumbnail URL building.

use std::sync::OnceLock;
use std::sync::RwLock;

static RESOLVER_BASE_URL: OnceLock<RwLock<String>> = OnceLock::new();

static RESOLVER_AUTH_TOKEN: OnceLock<RwLock<Option<String>>> = OnceLock::new();

pub fn set_resolver_base_url(base_url: &str) {
    if let Ok(mut current) = resolver_base_url().write() {
        *current = base_url.trim().trim_end_matches('/').to_string();
    }
}

pub(crate) fn resolver_base_url() -> &'static RwLock<String> {
    RESOLVER_BASE_URL.get_or_init(|| RwLock::new(String::new()))
}

/// Keep the active Adult Hub token available for image endpoints that use the
/// same authentication contract as Resolver pHash operations. The request layer
/// only sends this token to the configured Resolver origin.
pub fn set_resolver_auth_token(token: Option<&str>) {
    if let Ok(mut current) = resolver_auth_token().write() {
        *current = token.filter(|value| !value.is_empty()).map(str::to_owned);
    }
}

pub(crate) fn resolver_auth_token() -> &'static RwLock<Option<String>> {
    RESOLVER_AUTH_TOKEN.get_or_init(|| RwLock::new(None))
}

pub fn phash_thumbnail_url(video_id: &str) -> Option<String> {
    let base = resolver_base_url().read().ok()?.clone();
    let video_id = video_id.trim();
    if base.is_empty() || !video_id.starts_with("telegram:") {
        return None;
    }
    // Canonical Telegram refs are `telegram:<channel>:<message>:<file>`.
    // Legacy resume rows used `telegram:<hash>` and have no resolver artwork.
    if video_id
        .trim_start_matches("telegram:")
        .matches(':')
        .count()
        < 2
    {
        return None;
    }
    Some(adult_hub_client::phash_thumbnail_url(
        &base,
        video_id,
        adult_hub_client::PhashApi::V1,
    ))
}

/// The pre-0.8.6 Resolver route for the same artwork. Only used after the
/// canonical route answered 404, and only on the configured Resolver origin.
pub fn legacy_phash_thumbnail_url(video_id: &str) -> Option<String> {
    let base = resolver_base_url().read().ok()?.clone();
    let video_id = video_id.trim();
    if base.is_empty() || !video_id.starts_with("telegram:") {
        return None;
    }
    if video_id
        .trim_start_matches("telegram:")
        .matches(':')
        .count()
        < 2
    {
        return None;
    }
    Some(adult_hub_client::phash_thumbnail_url(
        &base,
        video_id,
        adult_hub_client::PhashApi::LegacyAdminV2,
    ))
}

/// Resolve Resolver-provided image URLs like the Android client does. Resolver
/// responses may contain relative paths or an `/admin/` URL generated for a
/// different external origin than the one configured in the desktop app.
pub fn resolve_resolver_thumbnail_url(url_or_path: &str) -> Option<String> {
    let value = url_or_path.trim();
    if value.is_empty() {
        return None;
    }

    let base = resolver_base_url().read().ok()?.clone();
    resolve_resolver_thumbnail_url_at(value, &base)
}

pub(crate) fn resolve_resolver_thumbnail_url_at(url_or_path: &str, base: &str) -> Option<String> {
    let value = url_or_path.trim();
    if value.is_empty() || value.starts_with("//") {
        return None;
    }
    if let Ok(image_url) = url::Url::parse(value) {
        if !matches!(image_url.scheme(), "http" | "https") {
            return None;
        }
        if !image_url.username().is_empty() || image_url.password().is_some() {
            return None;
        }
        let is_rewrite_route = image_url.path().starts_with("/admin/")
            || image_url.path() == "/admin"
            || image_url.path().starts_with("/api/v1/artwork/")
            || image_url.path() == "/api/v1/artwork";

        if is_rewrite_route {
            if base.is_empty() {
                return None;
            }
            let configured_origin = url::Url::parse(base).ok()?;
            if !matches!(configured_origin.scheme(), "http" | "https") {
                return None;
            }
            let mut configured = configured_origin.clone();
            let base_path = configured_origin.path().trim_end_matches('/');
            let target_path = image_url.path();
            let full_path = if base_path.is_empty() {
                target_path.to_string()
            } else {
                format!("{base_path}{target_path}")
            };
            configured.set_path(&full_path);
            configured.set_query(image_url.query());
            configured.set_fragment(image_url.fragment());
            return Some(configured.into());
        }
        return Some(image_url.to_string());
    }

    if base.is_empty() {
        return None;
    }
    let mut base_url = url::Url::parse(base).ok()?;
    if !matches!(base_url.scheme(), "http" | "https") {
        return None;
    }
    let (without_frag, frag) = match value.split_once('#') {
        Some((w, f)) => (w, Some(f)),
        None => (value, None),
    };
    let (path_only, query) = match without_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_frag, None),
    };
    let base_path = base_url.path().trim_end_matches('/');
    let rel_path = path_only.trim_start_matches('/');
    let full_path = if base_path.is_empty() {
        format!("/{rel_path}")
    } else {
        format!("{base_path}/{rel_path}")
    };
    base_url.set_path(&full_path);
    base_url.set_query(query);
    base_url.set_fragment(frag);
    matches!(base_url.scheme(), "http" | "https").then(|| base_url.to_string())
}
