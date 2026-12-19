//! Which playback-quality contract the connected server accepts.
//!
//! Backend 0.8.6 announces `capabilities.playback_quality_metrics_version` and
//! rejects a v2 report that lacks any of its NOT NULL counters, because the
//! database still cannot store "not measured". A report may therefore only claim
//! v2 when the server announced it *and* every one of those counters was really
//! measured — a zero standing in for a missing sample would be a lie the server
//! cannot detect.
//!
//! The announcement is cached per server **and** account, and the entry carries
//! the key it was learned for: a read for a different server or account answers
//! "unknown", so a missed invalidation can never leak a v2 confirmation into the
//! next session.

use adult_hub_client::ApiVersionResponse;
use std::sync::{Arc, Mutex};

/// Identity a cached answer belongs to: normalised server address and account.
///
/// Deliberately the same string the local store scopes progress and history by:
/// one definition means the cache and the database can never disagree about
/// which account a server address belongs to.
pub(crate) fn scope_key(server_url: &str, username: &str) -> String {
    adult_hub_storage::account_scope_key(server_url, username)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QualityMetricsEntry {
    /// Server/account this answer was learned for.
    pub key: String,
    /// Announced metrics contract; `None` means the server reported no
    /// capability at all (0.8.5 and older), which is *not* a guess of v1.
    pub server_metrics_version: Option<u32>,
}

/// Session-scoped cache: filled once per server/account from `/api/v1/version`.
pub(crate) type SharedQualityMetrics = Arc<Mutex<Option<QualityMetricsEntry>>>;

pub(crate) fn new_shared_quality_metrics() -> SharedQualityMetrics {
    Arc::new(Mutex::new(None))
}

pub(crate) fn clear_quality_metrics(cache: &SharedQualityMetrics) {
    *cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Records what a successful `/api/v1/version` answer announced for `key`.
pub(crate) fn remember_from_version(
    cache: &SharedQualityMetrics,
    key: &str,
    response: &ApiVersionResponse,
) {
    *cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(QualityMetricsEntry {
        key: key.to_string(),
        server_metrics_version: response.playback_quality_metrics_version(),
    });
}

/// The cached contract, but only for the account it was learned for.
///
/// `None` covers every uncertain case on purpose: nothing cached, a cache entry
/// from another server/account, and a server that announced no capability.
pub(crate) fn cached_quality_metrics(
    cache: &SharedQualityMetrics,
    key: Option<&str>,
) -> Option<u32> {
    let entry = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()?;
    match key {
        Some(key) if entry.key == key => entry.server_metrics_version,
        _ => None,
    }
}

/// The gate: v2 needs the server's confirmation **and** a complete sample.
///
/// Everything else stays on v1, which is the contract that accepts a report
/// without the counters this player cannot measure.
pub(crate) fn metrics_version_for_report(
    server_metrics_version: Option<u32>,
    sample_complete: bool,
) -> u32 {
    match server_metrics_version {
        Some(version) if version >= 2 && sample_complete => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version_response(json: &str) -> ApiVersionResponse {
        serde_json::from_str(json).expect("version response parses")
    }

    const V2_SERVER: &str = r#"{
        "api_version": "v1",
        "supported_versions": ["v1"],
        "server_version": "0.8.6",
        "status": "ok",
        "capabilities": {"playback_quality_metrics_version": 2, "video_phash": true}
    }"#;

    const LEGACY_SERVER: &str = r#"{
        "api_version": "v1",
        "supported_versions": ["v1"],
        "server_version": "0.8.5",
        "status": "ok"
    }"#;

    #[test]
    fn v2_needs_both_the_confirmation_and_a_complete_sample() {
        assert_eq!(metrics_version_for_report(Some(2), true), 2);
        assert_eq!(
            metrics_version_for_report(Some(2), false),
            1,
            "an incomplete sample must never claim v2"
        );
        assert_eq!(
            metrics_version_for_report(Some(3), true),
            2,
            "a newer contract is reported with the version this client speaks"
        );
        assert_eq!(metrics_version_for_report(Some(1), true), 1);
        assert_eq!(
            metrics_version_for_report(None, true),
            1,
            "a server that announced nothing is not upgraded"
        );
    }

    #[test]
    fn the_announcement_is_cached_for_its_own_server_and_account() {
        let cache = new_shared_quality_metrics();
        let key = scope_key("http://hub-a.local/", "alice");
        remember_from_version(&cache, &key, &version_response(V2_SERVER));

        assert_eq!(cached_quality_metrics(&cache, Some(key.as_str())), Some(2));
        assert_eq!(
            cached_quality_metrics(
                &cache,
                Some(scope_key("http://hub-b.local", "alice").as_str())
            ),
            None,
            "another server never inherits the announcement"
        );
        assert_eq!(
            cached_quality_metrics(
                &cache,
                Some(scope_key("http://hub-a.local", "bob").as_str())
            ),
            None,
            "another account never inherits the announcement"
        );
        assert_eq!(
            cached_quality_metrics(&cache, None),
            None,
            "no session means no confirmation"
        );
    }

    #[test]
    fn a_legacy_server_and_a_failed_probe_keep_the_report_on_v1() {
        let cache = new_shared_quality_metrics();
        let key = scope_key("http://hub-a.local", "alice");
        remember_from_version(&cache, &key, &version_response(LEGACY_SERVER));

        // 0.8.5: the server answered, but announced no contract.
        assert_eq!(cached_quality_metrics(&cache, Some(key.as_str())), None);
        assert_eq!(
            metrics_version_for_report(cached_quality_metrics(&cache, Some(key.as_str())), true),
            1,
            "a v1-only server is never sent a v2 report"
        );

        // A failed probe leaves the cache empty instead of guessing.
        let empty = new_shared_quality_metrics();
        assert_eq!(cached_quality_metrics(&empty, Some(key.as_str())), None);
        assert_eq!(
            metrics_version_for_report(cached_quality_metrics(&empty, Some(key.as_str())), true),
            1
        );
    }

    #[test]
    fn clearing_the_cache_drops_the_confirmation() {
        let cache = new_shared_quality_metrics();
        let key = scope_key("http://hub-a.local", "alice");
        remember_from_version(&cache, &key, &version_response(V2_SERVER));
        assert_eq!(cached_quality_metrics(&cache, Some(key.as_str())), Some(2));

        clear_quality_metrics(&cache);
        assert_eq!(cached_quality_metrics(&cache, Some(key.as_str())), None);
    }

    #[test]
    fn a_re_announcement_for_another_account_replaces_the_entry() {
        let cache = new_shared_quality_metrics();
        let alice = scope_key("http://hub-a.local", "alice");
        let bob = scope_key("http://hub-a.local", "bob");
        remember_from_version(&cache, &alice, &version_response(V2_SERVER));
        remember_from_version(&cache, &bob, &version_response(LEGACY_SERVER));

        assert_eq!(cached_quality_metrics(&cache, Some(alice.as_str())), None);
        assert_eq!(cached_quality_metrics(&cache, Some(bob.as_str())), None);
    }

    #[test]
    fn the_scope_key_separates_servers_and_accounts() {
        assert_eq!(
            scope_key("http://Hub-A.local/", " alice "),
            scope_key("http://hub-a.local", "alice")
        );
        assert_ne!(
            scope_key("http://hub-a.local", "alice"),
            scope_key("http://hub-b.local", "alice")
        );
        assert_ne!(
            scope_key("http://hub-a.local", "alice"),
            scope_key("http://hub-a.local", "bob")
        );
    }
}
