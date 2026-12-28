//! Applies the server's `adaptive_buffering` advice to the running player.
//!
//! The advice is a ceiling, not an instruction to re-plan the buffer: `buffer_advice`
//! narrows the forward byte budget and the resume threshold, and this module keeps it
//! off the playback start path. Reading `/api/v1/playback/capabilities` here would add
//! a round trip (up to 30 s, with retries) before the first frame, so the response is
//! cached and applied from the next start instead.
//!
//! A ceiling that outlives the situation it was measured in is a defect, so the cached
//! copy carries two guards: the film it was received for and its age. Either can retire
//! it, and retiring one that is still written into mpv restores the profile defaults.

use adult_hub_client::AdultHubClient;
use adult_hub_player::{BufferAdvice, BufferProfile, EffectiveBuffer, Player};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The server recomputes the advice per request, so a short window is enough to
/// follow memory pressure as it appears and clears.
const ADVICE_TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct CachedAdvice {
    fetched_at: Option<Instant>,
    /// The film whose start received this advice. The server answer is not tagged
    /// with one, so the client has to remember whose numbers it is holding.
    bound_to: Option<String>,
    advice: Option<BufferAdvice>,
    /// Whether the player currently holds advice-derived values instead of the
    /// profile's own.
    applied: bool,
}

static CACHE: OnceLock<Mutex<CachedAdvice>> = OnceLock::new();
static REFRESH_RUNNING: AtomicBool = AtomicBool::new(false);

fn cache() -> &'static Mutex<CachedAdvice> {
    CACHE.get_or_init(|| Mutex::new(CachedAdvice::default()))
}

/// What the cache knows about the advice, as of one playback start.
pub(crate) struct AdviceView<'a> {
    pub advice: Option<&'a BufferAdvice>,
    pub bound_to: Option<&'a str>,
    pub age: Option<Duration>,
    pub applied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ceiling {
    /// Leave the player alone: no usable advice, and none of ours is installed.
    Hold,
    /// Narrow the player to these values.
    Apply(EffectiveBuffer),
    /// The advice behind the installed values is gone: give the profile back.
    Restore,
}

/// The advice steers a player only while it is fresh and belongs to this film.
///
/// `v0.8.24` answers from whichever session the server last saw, so a number received
/// while starting film A says nothing about film B. Treating the binding as part of
/// freshness is what keeps a change of film from inheriting a stranger's ceiling.
fn usable_advice<'a>(view: &AdviceView<'a>, item_id: &str) -> Option<&'a BufferAdvice> {
    if view.age.is_none_or(|age| age >= ADVICE_TTL) {
        return None;
    }
    let advice = view.advice?;
    (view.bound_to == Some(item_id)).then_some(advice)
}

pub(crate) fn ceiling_for(
    view: &AdviceView,
    item_id: &str,
    profile: BufferProfile,
    bitrate_bps: Option<f64>,
) -> Ceiling {
    let base = EffectiveBuffer::from_profile(profile);
    let Some(advice) = usable_advice(view, item_id) else {
        return if view.applied {
            Ceiling::Restore
        } else {
            Ceiling::Hold
        };
    };
    let effective = advice.effective(profile, bitrate_bps);
    match (effective == base, view.applied) {
        // Pressure cleared, but the narrowed values are still installed.
        (true, true) => Ceiling::Restore,
        (true, false) => Ceiling::Hold,
        (false, _) => Ceiling::Apply(effective),
    }
}

/// Narrows the player to the cached ceiling when one applies to this film, schedules a
/// background refresh otherwise, and restores the profile when the advice behind the
/// installed values has expired or moved to another film.
/// Never blocks: the first playback after a server-side change keeps the previous
/// settings, the next one carries the new ceiling.
pub(crate) fn apply_adaptive_buffer_ceiling(
    player: &Player,
    client: &AdultHubClient,
    bitrate_bps: Option<f64>,
    item_id: &str,
) {
    let profile = player.buffer_profile();
    let (decision, reason, needs_refresh) = {
        let Ok(guard) = cache().lock() else {
            return;
        };
        let view = AdviceView {
            advice: guard.advice.as_ref(),
            bound_to: guard.bound_to.as_deref(),
            age: guard.fetched_at.map(|fetched| fetched.elapsed()),
            applied: guard.applied,
        };
        (
            ceiling_for(&view, item_id, profile, bitrate_bps),
            advice_reason(&guard),
            usable_advice(&view, item_id).is_none(),
        )
    };

    if needs_refresh {
        schedule_refresh(client.clone(), item_id.to_string());
    }

    match decision {
        Ceiling::Hold => {}
        Ceiling::Restore => match player.set_buffer_profile(profile) {
            Ok(()) => {
                set_applied(false);
                crate::diagnostics::GLOBAL_LOG.i(
                    "Player",
                    &format!(
                        "Buffer ceiling retired ({reason} for {item_id}): restored the {} profile",
                        profile.id()
                    ),
                );
            }
            Err(error) => crate::diagnostics::GLOBAL_LOG.w(
                "Player",
                &format!("Could not restore the buffer profile: {error}"),
            ),
        },
        Ceiling::Apply(effective) => match player.set_buffer_params(profile, &effective) {
            Ok(()) => {
                set_applied(true);
                crate::diagnostics::GLOBAL_LOG.i(
                    "Player",
                    &format!(
                        "Buffer ceiling from server advice ({reason}): max_bytes={}, back_bytes={}, readahead={}s, wait={}s",
                        effective.demuxer_max_bytes,
                        effective.demuxer_max_back_bytes,
                        effective.demuxer_readahead_secs,
                        effective.cache_pause_wait
                    ),
                );
            }
            Err(error) => {
                set_applied(false);
                crate::diagnostics::GLOBAL_LOG.w(
                    "Player",
                    &format!("Could not apply server buffer ceiling: {error}"),
                );
            }
        },
    }
}

fn advice_reason(guard: &MutexGuard<'_, CachedAdvice>) -> String {
    guard
        .advice
        .as_ref()
        .and_then(|advice| advice.reason.clone())
        .unwrap_or_else(|| "unspecified".to_string())
}

fn set_applied(applied: bool) {
    if let Ok(mut guard) = cache().lock() {
        guard.applied = applied;
    }
}

/// Drops advice-derived values after the stream has been handed to another rendition.
///
/// The byte budget is priced at the bitrate of the rendition it was computed for. A
/// quality switch reloads the source at a different bitrate without going through the
/// start path, so the old budget would cap the new stream - and a ceiling sized for a
/// lower rendition starves a higher one. The cached advice survives: it is a set of
/// server windows, not a byte count, and the next start re-prices it.
pub(crate) fn retire_applied_ceiling(player: &Player) {
    let was_applied = cache().lock().is_ok_and(|guard| guard.applied);
    if !was_applied {
        return;
    }
    let profile = player.buffer_profile();
    match player.set_buffer_profile(profile) {
        Ok(()) => {
            set_applied(false);
            crate::diagnostics::GLOBAL_LOG.i(
                "Player",
                &format!(
                    "Quality changed: buffer ceiling dropped, the {} profile governs until advice is re-priced",
                    profile.id()
                ),
            );
        }
        Err(error) => crate::diagnostics::GLOBAL_LOG.w(
            "Player",
            &format!("Could not drop the buffer ceiling for the new rendition: {error}"),
        ),
    }
}

fn schedule_refresh(client: AdultHubClient, item_id: String) {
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
                    // A backend that declares nothing clears the cached advice, so the
                    // next start runs on the profile instead of a remembered ceiling.
                    guard.advice = outcome;
                    guard.bound_to = Some(item_id);
                    guard.fetched_at = Some(Instant::now());
                }
            }
            REFRESH_RUNNING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        REFRESH_RUNNING.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BITRATE: Option<f64> = Some(6_000_000.0);
    const FRESH: Duration = Duration::from_secs(5);

    fn pressure() -> BufferAdvice {
        BufferAdvice::from_json(Some(&json!({
            "recommended_profile": "low_memory",
            "target_buffer_seconds": 8.0,
            "min_buffer_ms": 5_000,
            "max_buffer_ms": 15_000,
            "rebuffer_ms": 2_500,
            "parallel_downloads": 1,
            "reason": "memory_pressure"
        })))
        .expect("pressure parses")
    }

    fn surplus() -> BufferAdvice {
        BufferAdvice::from_json(Some(&json!({
            "max_buffer_ms": 3_600_000.0,
            "rebuffer_ms": 60_000.0,
            "reason": "default"
        })))
        .expect("a surplus window parses")
    }

    fn view<'a>(
        advice: Option<&'a BufferAdvice>,
        bound_to: Option<&'a str>,
        age: Option<Duration>,
        applied: bool,
    ) -> AdviceView<'a> {
        AdviceView {
            advice,
            bound_to,
            age,
            applied,
        }
    }

    fn decide(
        advice: Option<&BufferAdvice>,
        bound_to: Option<&str>,
        age: Option<Duration>,
        applied: bool,
        starting: &str,
        profile: BufferProfile,
        bitrate: Option<f64>,
    ) -> Ceiling {
        ceiling_for(
            &view(advice, bound_to, age, applied),
            starting,
            profile,
            bitrate,
        )
    }

    #[test]
    fn a_fresh_advice_bound_to_this_film_narrows_the_player() {
        let advice = pressure();
        let decision = decide(
            Some(&advice),
            Some("film-a"),
            Some(FRESH),
            false,
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        let Ceiling::Apply(effective) = decision else {
            panic!("expected the ceiling to apply, got {decision:?}");
        };
        // 15 s of a 6 Mbps stream is 11_250_000 B, below the 160 M profile default.
        assert_eq!(effective.demuxer_max_bytes, "11250000");
        assert_eq!(
            effective,
            advice.effective(BufferProfile::Standard, BITRATE)
        );
    }

    #[test]
    fn a_film_other_than_the_one_we_are_starting_cannot_set_a_ceiling() {
        let advice = pressure();
        let decision = decide(
            Some(&advice),
            Some("film-a"),
            Some(FRESH),
            false,
            "film-b",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Hold);
    }

    #[test]
    fn an_unbound_cache_entry_is_not_advice_either() {
        let advice = pressure();
        let decision = decide(
            Some(&advice),
            None,
            Some(FRESH),
            false,
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Hold);
    }

    #[test]
    fn a_ceiling_inherited_from_another_film_is_taken_back_on_the_next_start() {
        let advice = pressure();
        let decision = decide(
            Some(&advice),
            Some("film-a"),
            Some(FRESH),
            true,
            "film-b",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Restore);
    }

    #[test]
    fn an_expired_advice_gives_the_profile_back() {
        let advice = pressure();
        let decision = decide(
            Some(&advice),
            Some("film-a"),
            Some(ADVICE_TTL + Duration::from_millis(1)),
            true,
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Restore);
    }

    #[test]
    fn an_advice_that_never_arrived_is_not_a_restoration() {
        // A cold cache has nothing to take back; restoring here would rewrite mpv on
        // every start for no reason.
        let decision = decide(
            None,
            None,
            None,
            false,
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Hold);
    }

    #[test]
    fn the_ttl_boundary_is_the_first_instant_that_is_no_longer_usable() {
        let advice = pressure();
        let usable = decide(
            Some(&advice),
            Some("f"),
            Some(ADVICE_TTL - Duration::from_millis(1)),
            false,
            "f",
            BufferProfile::Standard,
            BITRATE,
        );
        let expired = decide(
            Some(&advice),
            Some("f"),
            Some(ADVICE_TTL),
            false,
            "f",
            BufferProfile::Standard,
            BITRATE,
        );
        assert!(matches!(usable, Ceiling::Apply(_)));
        assert_eq!(expired, Ceiling::Hold);
    }

    #[test]
    fn cleared_pressure_restores_the_profile_instead_of_holding_a_stale_ceiling() {
        // The server is back to a surplus window, so the advice no longer narrows
        // anything - but the old narrowed values are still in mpv.
        let advice = surplus();
        let decision = decide(
            Some(&advice),
            Some("film-a"),
            Some(FRESH),
            true,
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Restore);
    }

    #[test]
    fn a_surplus_advice_with_nothing_installed_changes_nothing() {
        let advice = surplus();
        let decision = decide(
            Some(&advice),
            Some("film-a"),
            Some(FRESH),
            false,
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Hold);
    }

    #[test]
    fn without_a_bitrate_a_pressure_advice_cannot_be_priced_and_does_not_touch_mpv() {
        // The desktop has no measured bitrate before the first frame, and its released
        // builds report `first_frame_ms` NULL, so a byte ceiling cannot be derived.
        // The advice must not invent a bitrate: an inert advice is no rewrite at all.
        let advice = pressure();
        let decision = decide(
            Some(&advice),
            Some("f"),
            Some(FRESH),
            false,
            "f",
            BufferProfile::Standard,
            None,
        );
        assert_eq!(decision, Ceiling::Hold);
    }

    #[test]
    fn only_a_shorter_resume_threshold_survives_a_missing_bitrate() {
        let advice = BufferAdvice::from_json(Some(
            &json!({"max_buffer_ms": 15_000.0, "rebuffer_ms": 800.0}),
        ))
        .expect("advice");
        let decision = decide(
            Some(&advice),
            Some("f"),
            Some(FRESH),
            false,
            "f",
            BufferProfile::Standard,
            None,
        );
        let Ceiling::Apply(effective) = decision else {
            panic!("a shorter resume threshold is still worth applying, got {decision:?}");
        };
        assert_eq!(effective.cache_pause_wait, "0.8");
        assert_eq!(effective.demuxer_max_bytes, "160M");
        assert_eq!(effective.demuxer_readahead_secs, "45");
    }

    #[test]
    fn every_profile_can_be_narrowed_and_returns_to_the_same_values() {
        let advice = pressure();
        for profile in BufferProfile::ALL {
            let base = EffectiveBuffer::from_profile(profile);
            let decision = decide(
                Some(&advice),
                Some("f"),
                Some(FRESH),
                false,
                "f",
                profile,
                BITRATE,
            );
            let Ceiling::Apply(effective) = decision else {
                panic!("{} must accept a ceiling, got {decision:?}", profile.id());
            };
            assert_ne!(effective, base, "{}", profile.id());
            // The seconds windows stay with the profile: the advice narrows bytes and
            // the resume threshold, nothing else.
            assert_eq!(
                effective.demuxer_readahead_secs,
                base.demuxer_readahead_secs
            );
            assert_eq!(effective.cache_secs, base.cache_secs);
            assert_eq!(
                effective.demuxer_max_back_bytes,
                base.demuxer_max_back_bytes
            );

            // A retired ceiling must land exactly back on the profile, or a film change
            // would leave a stale number installed.
            let retired = decide(
                Some(&advice),
                Some("other"),
                Some(FRESH),
                true,
                "f",
                profile,
                BITRATE,
            );
            assert_eq!(retired, Ceiling::Restore);
        }
    }

    #[test]
    fn an_unusable_advice_object_is_inert_even_when_fresh() {
        // A backend that sends `{}` or a `recommended_profile` with no numbers has no
        // say over this player at all.
        for raw in [
            json!({}),
            json!({"recommended_profile": "large"}),
            json!(true),
        ] {
            assert!(BufferAdvice::from_json(Some(&raw)).is_none());
        }
        let decision = decide(
            None,
            Some("f"),
            Some(FRESH),
            false,
            "f",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Hold);
    }
}
