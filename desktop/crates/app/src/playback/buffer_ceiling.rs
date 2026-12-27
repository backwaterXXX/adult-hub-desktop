//! Applies the server's `adaptive_buffering` advice to the running player.
//!
//! The advice is a ceiling, not an instruction to re-plan the buffer: `buffer_advice`
//! narrows the forward byte budget and the resume threshold, and this module keeps it
//! off the playback start path. Reading `/api/v1/playback/capabilities` here would add
//! a round trip (up to 30 s, with retries) before the first frame, so the response is
//! cached and applied from the next start instead.

use adult_hub_client::AdultHubClient;
use adult_hub_player::{BufferAdvice, EffectiveBuffer, Player};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The server recomputes the advice per request, so a short window is enough to
/// follow memory pressure as it appears and clears.
const ADVICE_TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct CachedAdvice {
    fetched_at: Option<Instant>,
    advice: Option<BufferAdvice>,
}

static CACHE: OnceLock<Mutex<CachedAdvice>> = OnceLock::new();
static REFRESH_RUNNING: AtomicBool = AtomicBool::new(false);

fn cache() -> &'static Mutex<CachedAdvice> {
    CACHE.get_or_init(|| Mutex::new(CachedAdvice::default()))
}

fn fresh_advice() -> Option<BufferAdvice> {
    let guard = cache().lock().ok()?;
    if guard.fetched_at?.elapsed() >= ADVICE_TTL {
        return None;
    }
    guard.advice.clone()
}

/// Narrows the player's buffer to the cached ceiling when one is available and
/// schedules a background refresh when the cached copy is missing or stale.
/// Never blocks: the first playback after a server-side change keeps the previous
/// settings, the next one carries the new ceiling.
pub(crate) fn apply_adaptive_buffer_ceiling(
    player: &Player,
    client: &AdultHubClient,
    bitrate_bps: Option<f64>,
) {
    schedule_refresh(client.clone());
    let Some(advice) = fresh_advice() else {
        return;
    };
    let profile = player.buffer_profile();
    let effective = advice.effective(profile, bitrate_bps);
    if effective == EffectiveBuffer::from_profile(profile) {
        return;
    }
    match player.set_buffer_params(profile, &effective) {
        Ok(()) => crate::diagnostics::GLOBAL_LOG.i(
            "Player",
            &format!(
                "Buffer ceiling from server advice ({}): max_bytes={}, back_bytes={}, readahead={}s, wait={}s",
                advice.reason.as_deref().unwrap_or("unspecified"),
                effective.demuxer_max_bytes,
                effective.demuxer_max_back_bytes,
                effective.demuxer_readahead_secs,
                effective.cache_pause_wait
            ),
        ),
        Err(error) => crate::diagnostics::GLOBAL_LOG.w(
            "Player",
            &format!("Could not apply server buffer ceiling: {error}"),
        ),
    }
}

fn schedule_refresh(client: AdultHubClient) {
    if REFRESH_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("buffer-advice".to_string())
        .spawn(move || {
            let outcome = match client.get_playback_capabilities() {
                Ok(capabilities) => Some(BufferAdvice::from_json(
                    capabilities.adaptive_buffering.as_ref(),
                )),
                Err(error) => {
                    crate::diagnostics::GLOBAL_LOG
                        .d("Player", &format!("Buffer advice unavailable: {error}"));
                    None
                }
            };
            if let Some(outcome) = outcome {
                if let Ok(mut guard) = cache().lock() {
                    guard.advice = outcome;
                    guard.fetched_at = Some(Instant::now());
                }
            }
            REFRESH_RUNNING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        REFRESH_RUNNING.store(false, Ordering::Release);
    }
}
