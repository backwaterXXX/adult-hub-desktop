//! Deciding what a generation request needs before it is sent.

use super::jobs::{PhashJobContext, publish_phash_message};
use crate::diagnostics::GLOBAL_LOG;
use adult_hub_client::TvItem;
use adult_hub_storage::StoredPhashJob;

pub fn resolve_phash_duration_us(
    runtime_ticks: Option<i64>,
    player_duration_ms: Option<u64>,
) -> Option<u64> {
    if let Some(ticks) = runtime_ticks {
        if ticks > 0 {
            let us = (ticks / 10) as u64;
            if us > 0 {
                return Some(us);
            }
        }
    }
    if let Some(ms) = player_duration_ms {
        if ms > 0 {
            return Some(ms * 1_000);
        }
    }
    None
}

/// What a generation request runs with once the gates in
/// `resolve_generation_inputs` have passed.
pub(super) struct GenerationInputs<'a> {
    pub(super) duration_us: u64,
    pub(super) token: &'a str,
}

/// Applies the stored-record, setting, duration, sign-in and resolver-URL gates.
/// `None` stops the job, with any message already published.
pub(super) fn resolve_generation_inputs<'a>(
    job: &PhashJobContext<'a>,
    stored: Option<&StoredPhashJob>,
    item: Option<&TvItem>,
    observed_duration_ms: Option<u64>,
    duration_override_us: Option<u64>,
) -> Option<GenerationInputs<'a>> {
    // If not stored and phash_on_playback setting is false, skip
    let phash_enabled = job
        .store
        .get_setting("phash_on_playback")
        .unwrap_or(None)
        .map(|s| s == "true" || s == "1")
        .unwrap_or(false);

    if stored.is_none() && !phash_enabled {
        return None;
    }

    let duration_us = duration_override_us
        .or_else(|| stored.and_then(|s| s.duration_us))
        .or_else(|| {
            item.and_then(|it| resolve_phash_duration_us(it.runtime_ticks, observed_duration_ms))
        });

    let Some(duration_us) = duration_us else {
        GLOBAL_LOG.i("PlaybackPhash", "skipped: duration unavailable");
        return None;
    };

    let Some(token) = job.token.filter(|t| !t.is_empty()) else {
        publish_phash_message(job, "Sign in to queue video matching", false);
        return None;
    };

    if job.resolver_url.is_empty() {
        publish_phash_message(job, "Set a Resolver URL to queue video matching", false);
        return None;
    }

    Some(GenerationInputs { duration_us, token })
}
