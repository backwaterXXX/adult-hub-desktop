//! What the connected server can actually do, and how the UI stays honest.
//!
//! Three 0.8.0 features have no capability flag in `/api/v1/version`:
//! curated discovery rows, seeded shuffling and the extended catalog filters.
//! The only reliable signal is the reported `server_version`, so this module
//! turns that string into a small feature set and caches it per session.
//!
//! A feature is never assumed from a successful request alone: an older server
//! ignores unknown query parameters and answers 200, which would otherwise let
//! the UI claim a filter is applied when nothing was filtered.

use std::sync::{Arc, Mutex};

/// The catalog features this client can use against a given server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CatalogCapabilities {
    /// `/api/v1/catalog/discover` exists and returns curated rows.
    pub(crate) discovery: bool,
    /// `sort=random` honours `seed`/`refresh` and echoes the seed back.
    pub(crate) seeded_random: bool,
    /// `watched_only`, `unwatched_only`, `year`, `min_height`, `recent_days`.
    pub(crate) extended_filters: bool,
}

impl CatalogCapabilities {
    /// Nothing beyond the 0.7.x catalog surface is assumed.
    pub(crate) const LEGACY: Self = Self {
        discovery: false,
        seeded_random: false,
        extended_filters: false,
    };
}

/// First version that ships discovery rows, seeded shuffling and the extended
/// filters (Adult Hub 0.8.0).
const EXTENDED_FROM: (u64, u64, u64) = (0, 8, 0);

/// Parses `MAJOR.MINOR.PATCH` prefixes such as `0.8.0` or `0.8.0-rc1+local`.
pub(crate) fn parse_server_version(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.trim();
    let core = core.split(['-', '+']).next().unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts.next()?.trim().parse().ok()?;
    let patch = parts
        .next()
        .map(|value| value.trim().parse().ok())
        .unwrap_or(Some(0))?;
    Some((major, minor, patch))
}

/// Feature set implied by a reported server version.
///
/// An unparsable version is treated as legacy: assuming new behaviour from a
/// string the client does not understand is exactly how a filter ends up
/// looking applied while the server ignores it.
pub(crate) fn capabilities_for_version(version: &str) -> CatalogCapabilities {
    match parse_server_version(version) {
        Some(parsed) if parsed >= EXTENDED_FROM => CatalogCapabilities {
            discovery: true,
            seeded_random: true,
            extended_filters: true,
        },
        _ => CatalogCapabilities::LEGACY,
    }
}

/// Session-scoped capability cache.
///
/// It is filled once per server/account, and every clear path (sign-out,
/// account switch, server change, library change) drops it so the next request
/// is judged against the server that actually answers.
pub(crate) type SharedCapabilities = Arc<Mutex<Option<CatalogCapabilities>>>;

pub(crate) fn new_shared_capabilities() -> SharedCapabilities {
    Arc::new(Mutex::new(None))
}

pub(crate) fn cached_capabilities(cache: &SharedCapabilities) -> Option<CatalogCapabilities> {
    *cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn remember_capabilities(cache: &SharedCapabilities, caps: CatalogCapabilities) {
    *cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(caps);
}

/// Forgets everything learned about the current server.
pub(crate) fn clear_capabilities(cache: &SharedCapabilities) {
    *cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Downgrades a cached feature after the server proved it does not have it.
///
/// Used when `/catalog/discover` answers 404 on a server that reported a new
/// enough version, or when a `sort=random` page comes back without a seed.
pub(crate) fn disable_feature(
    cache: &SharedCapabilities,
    disable: impl FnOnce(&mut CatalogCapabilities),
) {
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut caps = guard.unwrap_or(CatalogCapabilities::LEGACY);
    disable(&mut caps);
    *guard = Some(caps);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_versions_get_every_080_feature() {
        for version in [
            "0.8.0",
            "0.8.1",
            "0.9.0",
            "1.0.0",
            "1.2.3-rc1",
            "0.8.0+local",
        ] {
            let caps = capabilities_for_version(version);
            assert!(caps.discovery, "{version}");
            assert!(caps.seeded_random, "{version}");
            assert!(caps.extended_filters, "{version}");
        }
    }

    #[test]
    fn older_or_unknown_versions_keep_the_legacy_surface() {
        for version in ["0.7.9", "0.7.55", "", "unknown", "0.x", "v0.8.0"] {
            let caps = capabilities_for_version(version);
            assert_eq!(caps, CatalogCapabilities::LEGACY, "{version:?}");
        }
    }

    #[test]
    fn version_prefixes_parse_without_a_patch_number() {
        assert_eq!(parse_server_version("0.8"), Some((0, 8, 0)));
        assert_eq!(parse_server_version(" 1.10.2 "), Some((1, 10, 2)));
        assert_eq!(parse_server_version("7"), None);
    }

    #[test]
    fn a_proved_missing_feature_is_remembered_and_dropped_on_clear() {
        let cache = new_shared_capabilities();
        assert_eq!(cached_capabilities(&cache), None);
        remember_capabilities(&cache, capabilities_for_version("0.8.0"));
        assert!(cached_capabilities(&cache).expect("cached").discovery);

        disable_feature(&cache, |caps| caps.discovery = false);
        let caps = cached_capabilities(&cache).expect("cached");
        assert!(!caps.discovery);
        // Only the failed feature is dropped; the rest stays usable.
        assert!(caps.seeded_random);

        clear_capabilities(&cache);
        assert_eq!(cached_capabilities(&cache), None);
    }
}
