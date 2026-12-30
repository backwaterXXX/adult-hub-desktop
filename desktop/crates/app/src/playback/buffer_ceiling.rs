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
//! The same binding cancels a refresh that is still on the wire when the viewer moves on:
//! its answer describes a film nobody is watching, and the film being watched is the one
//! the worker asks about next.

use adult_hub_client::AdultHubClient;
use adult_hub_player::{BufferAdvice, BufferProfile, EffectiveBuffer, Player};
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// The request the cache is still waiting for, as `(sequence, film)`.
    wanted: Option<(u64, String)>,
    /// Whether one worker owns the single `capabilities` slot.
    worker: bool,
}

static CACHE: OnceLock<Mutex<CachedAdvice>> = OnceLock::new();
static REFRESH_SEQ: AtomicU64 = AtomicU64::new(0);

fn cache() -> &'static Mutex<CachedAdvice> {
    CACHE.get_or_init(|| Mutex::new(CachedAdvice::default()))
}

/// What the worker does after an answer reaches the cache.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkerStep {
    /// Nothing newer is waiting: the worker may exit and release its slot.
    Done,
    /// A later film superseded this request; ask again for the one being waited for.
    Refetch,
}

/// Records a request and reports whether the caller has to start the worker.
///
/// Claiming the slot under the same lock that stores the request is what keeps a
/// switch from being recorded after the worker looked at it and before it quit.
fn register_refresh(guard: &mut CachedAdvice, seq: u64, item_id: String) -> bool {
    guard.wanted = Some((seq, item_id));
    if guard.worker {
        return false;
    }
    guard.worker = true;
    true
}

/// What a `capabilities` round trip brought back.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AdviceAnswer {
    /// The backend answered. `None` inside it means it declares no advice at all,
    /// which retires the remembered ceiling instead of confirming it.
    Received(Option<BufferAdvice>),
    /// The request did not get through: nothing was learned about this film.
    Unreachable,
}

/// Writes an arriving answer, if it is the answer anybody still waits for.
///
/// The viewer can change the film while the request is on the wire, and an advice
/// received for the outgoing film describes neither the incoming one nor the memory
/// the player has now. Such an answer is dropped, and the worker is sent back for the
/// film the cache waits for - so a switch loses a round trip, never the refresh.
fn deliver_advice(
    guard: &mut CachedAdvice,
    seq: u64,
    item_id: &str,
    answer: AdviceAnswer,
) -> WorkerStep {
    match &guard.wanted {
        // Somebody changed the film while this request was in flight.
        Some((wanted, _)) if *wanted != seq => return WorkerStep::Refetch,
        // Already published, or nothing waits for it any more.
        None => {
            guard.worker = false;
            return WorkerStep::Done;
        }
        Some(_) => {}
    }
    guard.wanted = None;
    // Releasing the slot below the same lock: a request arriving now either sees the
    // worker still holding it or claims it and spawns a worker of its own.
    guard.worker = false;
    match answer {
        // Nothing was learned, so nothing is rewritten: a remembered ceiling stays
        // usable only until its TTL, which is what retires it if the server is gone.
        AdviceAnswer::Unreachable => {}
        // A backend that declares nothing clears the cached advice, so the next start
        // runs on the profile instead of on a remembered ceiling.
        AdviceAnswer::Received(advice) => {
            guard.advice = advice;
            guard.bound_to = Some(item_id.to_string());
            guard.fetched_at = Some(Instant::now());
        }
    }
    WorkerStep::Done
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
/// server windows, not a byte count, and [`reprice_ceiling_for_rendition`] turns it back
/// into a budget for the rendition that is now playing.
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

/// Re-prices the remembered advice for the rendition a quality switch just took over.
///
/// A switch changes the bytes per second of the material, not the film, so the advice
/// behind the ceiling is still the server's answer while its price is not. Unlike the
/// start path this never schedules a refresh: the switch already paid for its own round
/// trip for the descriptor, and a second `capabilities` request per quality change is
/// precisely the extra traffic the ceiling must not add. Without usable advice for this
/// film the profile the caller restored is the right answer, so nothing is written.
pub(crate) fn reprice_ceiling_for_rendition(
    player: &Player,
    item_id: &str,
    bitrate_bps: Option<f64>,
) {
    let profile = player.buffer_profile();
    let decision = {
        let Ok(guard) = cache().lock() else {
            return;
        };
        ceiling_for(
            &AdviceView {
                advice: guard.advice.as_ref(),
                bound_to: guard.bound_to.as_deref(),
                age: guard.fetched_at.map(|fetched| fetched.elapsed()),
                applied: guard.applied,
            },
            item_id,
            profile,
            bitrate_bps,
        )
    };
    let Ceiling::Apply(effective) = decision else {
        return;
    };
    match player.set_buffer_params(profile, &effective) {
        Ok(()) => {
            set_applied(true);
            crate::diagnostics::GLOBAL_LOG.i(
                "Player",
                &format!(
                    "Buffer ceiling re-priced for {item_id}: max_bytes={}, wait={}s",
                    effective.demuxer_max_bytes, effective.cache_pause_wait
                ),
            );
        }
        Err(error) => {
            set_applied(false);
            crate::diagnostics::GLOBAL_LOG.w(
                "Player",
                &format!("Could not re-price the buffer ceiling for the new rendition: {error}"),
            );
        }
    }
}

fn schedule_refresh(client: AdultHubClient, item_id: String) {
    let seq = REFRESH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let start_worker = {
        let Ok(mut guard) = cache().lock() else {
            return;
        };
        register_refresh(&mut guard, seq, item_id)
    };
    if !start_worker {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("buffer-advice".to_string())
        .spawn(move || run_refresh_worker(client));
    if spawned.is_err() {
        release_worker_slot();
    }
}

/// Answers the newest request the cache holds, and keeps answering while the viewer
/// keeps switching films, so that the last film watched is the one described.
fn run_refresh_worker(client: AdultHubClient) {
    loop {
        let pending = {
            let Ok(guard) = cache().lock() else {
                return;
            };
            guard.wanted.clone()
        };
        let Some((seq, item_id)) = pending else {
            return;
        };
        let answer = match client.get_playback_capabilities() {
            Ok(capabilities) => AdviceAnswer::Received(BufferAdvice::from_json(
                capabilities.adaptive_buffering.as_ref(),
            )),
            Err(error) => {
                crate::diagnostics::GLOBAL_LOG
                    .d("Player", &format!("Buffer advice unavailable: {error}"));
                AdviceAnswer::Unreachable
            }
        };
        let step = match cache().lock() {
            Ok(mut guard) => deliver_advice(&mut guard, seq, &item_id, answer),
            Err(_) => return,
        };
        if step == WorkerStep::Done {
            return;
        }
    }
}

fn release_worker_slot() {
    if let Ok(mut guard) = cache().lock() {
        guard.worker = false;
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
    fn a_rendition_switch_re_prices_the_same_advice_at_the_incoming_bitrate() {
        let advice = pressure();
        // What the start installed for the 6 Mbps rendition the viewer is watching.
        let start = decide(
            Some(&advice),
            Some("film-a"),
            Some(FRESH),
            false,
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        let Ceiling::Apply(installed) = start else {
            panic!("the start was expected to narrow the player, got {start:?}");
        };
        // Switching to a 24 Mbps rendition keeps the film, so the advice is still the
        // server's answer - but 15 s of the new stream is 45 MB, not 11.25 MB.
        let switch = decide(
            Some(&advice),
            Some("film-a"),
            Some(FRESH),
            false,
            "film-a",
            BufferProfile::Standard,
            Some(24_000_000.0),
        );
        let Ceiling::Apply(effective) = switch else {
            panic!("a switch has to re-price the advice it still holds, got {switch:?}");
        };
        assert_eq!(effective.demuxer_max_bytes, "45000000");
        assert_ne!(
            effective.demuxer_max_bytes, installed.demuxer_max_bytes,
            "the incoming rendition was handed the previous stream's byte budget"
        );
        // The seconds windows belong to the profile: a switch is not a recalibration.
        assert_eq!(effective.demuxer_readahead_secs, "45");
        assert_eq!(effective.cache_secs, "45");
        assert_eq!(effective.demuxer_max_back_bytes, "48M");
    }

    #[test]
    fn a_switch_cannot_price_a_ceiling_from_advice_it_no_longer_holds() {
        let advice = pressure();
        let incoming = Some(24_000_000.0);
        // Expired, bound to another film, or unpriced: the profile the switch restored
        // is the correct answer, and no fresh `capabilities` request is owed to it.
        for (bound_to, age, bitrate, why) in [
            (Some("film-a"), ADVICE_TTL, incoming, "an expired advice"),
            (Some("film-b"), FRESH, incoming, "another film's advice"),
            (
                Some("film-a"),
                FRESH,
                None,
                "a rendition with no reported size",
            ),
        ] {
            assert_eq!(
                decide(
                    Some(&advice),
                    bound_to,
                    Some(age),
                    false,
                    "film-a",
                    BufferProfile::Standard,
                    bitrate,
                ),
                Ceiling::Hold,
                "{why} must not set a ceiling on the new rendition"
            );
        }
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

    fn cache_with(
        advice: Option<BufferAdvice>,
        bound_to: Option<&str>,
        applied: bool,
    ) -> CachedAdvice {
        CachedAdvice {
            fetched_at: advice.as_ref().map(|_| Instant::now()),
            bound_to: bound_to.map(str::to_string),
            advice,
            applied,
            wanted: None,
            worker: false,
        }
    }

    #[test]
    fn a_film_change_supersedes_the_advice_request_still_on_the_wire() {
        let mut cache = CachedAdvice::default();
        assert!(
            register_refresh(&mut cache, 1, "film-a".to_string()),
            "the first request owns the worker slot"
        );
        assert!(
            !register_refresh(&mut cache, 2, "film-b".to_string()),
            "a switch must not stack capabilities round trips"
        );
        assert_eq!(cache.wanted, Some((2, "film-b".to_string())));

        let step = deliver_advice(
            &mut cache,
            1,
            "film-a",
            AdviceAnswer::Received(Some(pressure())),
        );
        assert_eq!(step, WorkerStep::Refetch, "film-a is not being watched");
        assert!(
            cache.advice.is_none(),
            "an obsolete answer publishes nothing"
        );
        assert!(cache.bound_to.is_none());
        assert!(cache.fetched_at.is_none());
        assert!(cache.worker, "the slot stays claimed for film-b");
    }

    #[test]
    fn the_worker_then_answers_for_the_film_the_viewer_reached() {
        let mut cache = CachedAdvice::default();
        register_refresh(&mut cache, 1, "film-a".to_string());
        register_refresh(&mut cache, 2, "film-b".to_string());
        deliver_advice(
            &mut cache,
            1,
            "film-a",
            AdviceAnswer::Received(Some(pressure())),
        );
        let step = deliver_advice(
            &mut cache,
            2,
            "film-b",
            AdviceAnswer::Received(Some(pressure())),
        );
        assert_eq!(step, WorkerStep::Done);
        assert_eq!(cache.bound_to.as_deref(), Some("film-b"));
        assert!(cache.wanted.is_none());
        assert!(
            !cache.worker,
            "the slot is released under the same lock that cleared the request"
        );
        let advice = cache.advice.as_ref().expect("film-b has advice now");
        let decision = ceiling_for(
            &view(Some(advice), cache.bound_to.as_deref(), Some(FRESH), false),
            "film-b",
            BufferProfile::Standard,
            BITRATE,
        );
        assert!(matches!(decision, Ceiling::Apply(_)));
    }

    #[test]
    fn a_burst_of_switches_leaves_the_last_film_in_charge() {
        let mut cache = CachedAdvice::default();
        for (seq, film) in ["a", "b", "c", "d"].into_iter().enumerate() {
            let owns_slot = register_refresh(&mut cache, seq as u64, film.to_string());
            assert_eq!(owns_slot, seq == 0, "one worker covers the whole burst");
        }
        for seq in 0..3 {
            let step = deliver_advice(
                &mut cache,
                seq,
                "a",
                AdviceAnswer::Received(Some(pressure())),
            );
            assert_eq!(step, WorkerStep::Refetch, "answer {seq} is obsolete");
        }
        let step = deliver_advice(&mut cache, 3, "d", AdviceAnswer::Received(Some(pressure())));
        assert_eq!(step, WorkerStep::Done);
        assert_eq!(cache.bound_to.as_deref(), Some("d"));
    }

    #[test]
    fn an_unreachable_backend_writes_nothing_and_releases_the_worker() {
        let mut cache = cache_with(Some(pressure()), Some("film-a"), true);
        register_refresh(&mut cache, 5, "film-a".to_string());
        let step = deliver_advice(&mut cache, 5, "film-a", AdviceAnswer::Unreachable);
        assert_eq!(step, WorkerStep::Done);
        // The failed round trip learns nothing, so it rewrites nothing: the remembered
        // advice keeps the age it had, which is what retires it.
        assert!(cache.advice.is_some());
        assert_eq!(cache.bound_to.as_deref(), Some("film-a"));
        assert!(cache.applied);
        assert!(cache.wanted.is_none());
        assert!(!cache.worker);
    }

    #[test]
    fn a_backend_that_stops_declaring_advice_clears_the_remembered_ceiling() {
        let mut cache = cache_with(Some(pressure()), Some("film-a"), true);
        register_refresh(&mut cache, 6, "film-a".to_string());
        let step = deliver_advice(&mut cache, 6, "film-a", AdviceAnswer::Received(None));
        assert_eq!(step, WorkerStep::Done);
        assert!(cache.advice.is_none());
        let decision = ceiling_for(
            &view(None, Some("film-a"), Some(FRESH), true),
            "film-a",
            BufferProfile::Standard,
            BITRATE,
        );
        assert_eq!(decision, Ceiling::Restore);
    }

    #[test]
    fn an_answer_that_nobody_waits_for_writes_nothing() {
        // The film moved on and its own answer already published: a late retry of the
        // request that is no longer wanted must not rebind the cache to its film.
        let mut cache = CachedAdvice::default();
        register_refresh(&mut cache, 7, "film-a".to_string());
        deliver_advice(
            &mut cache,
            7,
            "film-a",
            AdviceAnswer::Received(Some(pressure())),
        );
        let step = deliver_advice(
            &mut cache,
            7,
            "film-a",
            AdviceAnswer::Received(Some(surplus())),
        );
        assert_eq!(step, WorkerStep::Done, "the worker may stop");
        assert_eq!(cache.advice, Some(pressure()), "the stale retry lost");
        assert_eq!(cache.bound_to.as_deref(), Some("film-a"));
        assert!(
            !cache.applied,
            "nothing was installed behind the viewer's back"
        );
    }
}
