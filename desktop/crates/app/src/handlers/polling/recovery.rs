//! Pure end-of-file / idle decisions.
//!
//! mpv reports `idle-active` and EOF for a moment on every seek while it
//! reopens the stream, so "the movie finished" needs more evidence than one
//! flag. Everything here is free of player handles and clocks so the decision
//! can be unit tested.
use adult_hub_player::Player;
use std::time::{Duration, Instant};

/// Window after a seek request in which mpv's `idle-active`, `eof-reached` and
/// position readings are transitional: mpv tears the demuxer down and reopens
/// the stream with a fresh range request, which flips those properties for a
/// moment even though playback is fine.
const SEEK_SETTLE_WINDOW: Duration = Duration::from_secs(5);
/// Consecutive 100 ms ticks mpv may report `idle-active` before the drop is
/// treated as a real failure.
const IDLE_TICKS_BEFORE_FAILURE: u32 = 5;
/// Ticks the load generation must stay unchanged before an idle streak counts.
const GENERATION_STABLE_TICKS: u32 = 2;
/// An EOF this close to the reported duration is the end of the movie.
const END_OF_FILE_TOLERANCE: Duration = Duration::from_secs(15);
/// A cut stream has to be at least this far from the end, and this fraction of
/// the whole runtime, before its EOF is treated as a dropout instead of the end
/// of the movie.
const END_OF_FILE_MIN_MISMATCH: Duration = Duration::from_secs(60);
const END_OF_FILE_MISMATCH_FRACTION: f64 = 0.1;

/// What one observation of mpv's transient state means for the current movie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlaybackVerdict {
    /// Nothing conclusive: a seek is still settling, or the idle streak is
    /// shorter than the guard. Leave playback alone.
    Undecided,
    /// The movie really finished: checkpoint it and advance.
    Ended,
    /// mpv dropped the file without reaching the end: recover, never advance.
    Dropped,
}

/// The raw readings a verdict is derived from. Free of player handles and
/// clocks so the decision itself is pure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PlaybackObservation {
    pub(super) idle_active: bool,
    pub(super) eof_reached: bool,
    pub(super) position: Option<f64>,
    pub(super) duration: Option<f64>,
    /// A seek request is younger than `SEEK_SETTLE_WINDOW`.
    pub(super) seek_in_flight: bool,
    /// Consecutive ticks that reported `idle-active`.
    pub(super) idle_ticks: u32,
    /// Ticks the load generation has been unchanged.
    pub(super) generation_stable_ticks: u32,
}

/// Decide whether an EOF or an idle reading may end the movie or only means mpv
/// lost the file. Seeking makes mpv report both states for a moment while it
/// reopens the stream, so a settling seek never produces a verdict, and an idle
/// streak needs a stable load generation before it counts.
pub(super) fn classify_playback_observation(obs: PlaybackObservation) -> PlaybackVerdict {
    if obs.eof_reached {
        if obs.position.is_none() && obs.seek_in_flight {
            // Neither mpv nor the mirrored UI clock has a position while the stream
            // is still reopening after a seek. `eof_ends_the_movie` has nothing to
            // compare such a reading against and would end the movie at half
            // length, so wait for the settle window to close.
            return PlaybackVerdict::Undecided;
        }
        if eof_ends_the_movie(obs.position, obs.duration) {
            return PlaybackVerdict::Ended;
        }
        if obs.seek_in_flight {
            // The stream was cut while mpv was settling a seek: wait for the
            // window to close instead of reacting to a half-open stream.
            return PlaybackVerdict::Undecided;
        }
        return PlaybackVerdict::Dropped;
    }
    if obs.seek_in_flight || !obs.idle_active {
        return PlaybackVerdict::Undecided;
    }
    if obs.idle_ticks >= IDLE_TICKS_BEFORE_FAILURE
        && obs.generation_stable_ticks >= GENERATION_STABLE_TICKS
    {
        PlaybackVerdict::Dropped
    } else {
        PlaybackVerdict::Undecided
    }
}

/// An EOF only proves the movie finished when the position agrees with the
/// duration. A stream that is cut short (the short read a seek can trigger)
/// reports the same EOF while the position is still far from the end.
fn eof_ends_the_movie(position: Option<f64>, duration: Option<f64>) -> bool {
    let Some(duration) = duration.filter(|value| value.is_finite() && *value > 0.0) else {
        // Unknown length (live or indeterminate): there is nothing to compare
        // an EOF against, so keep trusting mpv as before.
        return true;
    };
    let Some(position) = position.filter(|value| value.is_finite() && *value >= 0.0) else {
        // mpv already released the position while unloading the file.
        return true;
    };
    let remaining = duration - position;
    let mismatch_floor =
        (duration * END_OF_FILE_MISMATCH_FRACTION).max(END_OF_FILE_MIN_MISMATCH.as_secs_f64());
    remaining <= END_OF_FILE_TOLERANCE.as_secs_f64() || remaining <= mismatch_floor
}

/// True while a seek request is younger than the settle window.
pub(super) fn seek_is_in_flight(last_seek_at: Option<Instant>, now: Instant) -> bool {
    last_seek_at.is_some_and(|at| now.saturating_duration_since(at) < SEEK_SETTLE_WINDOW)
}

/// Tick counters behind `PlaybackObservation`.
#[derive(Default)]
pub(super) struct DropoutTracker {
    generation: u64,
    generation_ticks: u32,
    idle_ticks: u32,
}

impl DropoutTracker {
    /// Fold one tick's readings in and return `(idle_ticks, generation_ticks)`.
    pub(super) fn observe(&mut self, player: &Player, idle_active: bool) -> (u32, u32) {
        let generation = player.load_generation();
        if generation == self.generation {
            self.generation_ticks = self.generation_ticks.saturating_add(1);
        } else {
            self.generation = generation;
            self.generation_ticks = 1;
        }
        if idle_active {
            self.idle_ticks = self.idle_ticks.saturating_add(1);
        } else {
            self.idle_ticks = 0;
        }
        (self.idle_ticks, self.generation_ticks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An observation of a healthy movie in the middle of its runtime; the
    /// tests below override just what they are about.
    fn playing_movie() -> PlaybackObservation {
        PlaybackObservation {
            idle_active: false,
            eof_reached: false,
            position: Some(120.0),
            duration: Some(600.0),
            seek_in_flight: false,
            idle_ticks: 0,
            generation_stable_ticks: 10,
        }
    }

    #[test]
    fn seek_in_flight_idle_is_not_a_failure() {
        // mpv reports idle-active while it reopens the stream for a seek; that
        // must never be escalated, no matter how long the streak already is.
        let verdict = classify_playback_observation(PlaybackObservation {
            idle_active: true,
            seek_in_flight: true,
            idle_ticks: IDLE_TICKS_BEFORE_FAILURE + 10,
            ..playing_movie()
        });
        assert_eq!(verdict, PlaybackVerdict::Undecided);
    }

    #[test]
    fn idle_active_stable_without_a_seek_is_a_failure() {
        let idle = PlaybackObservation {
            idle_active: true,
            idle_ticks: IDLE_TICKS_BEFORE_FAILURE,
            ..playing_movie()
        };
        assert_eq!(
            classify_playback_observation(idle),
            PlaybackVerdict::Dropped
        );

        // One tick short of the guard, or while the load generation is still
        // settling, the drop is not declared yet.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                idle_ticks: IDLE_TICKS_BEFORE_FAILURE - 1,
                ..idle
            }),
            PlaybackVerdict::Undecided
        );
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                generation_stable_ticks: GENERATION_STABLE_TICKS - 1,
                ..idle
            }),
            PlaybackVerdict::Undecided
        );
    }

    #[test]
    fn eof_at_the_end_of_a_known_duration_is_an_end_not_a_stall() {
        let verdict = classify_playback_observation(PlaybackObservation {
            eof_reached: true,
            position: Some(600.0),
            duration: Some(600.0),
            ..playing_movie()
        });
        assert_eq!(verdict, PlaybackVerdict::Ended);

        // mpv releases time-pos while unloading, so a missing position is not
        // evidence against the end.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: None,
                ..playing_movie()
            }),
            PlaybackVerdict::Ended
        );

        // Dragging the bar to the end is a real end even inside the seek window.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: Some(598.0),
                seek_in_flight: true,
                ..playing_movie()
            }),
            PlaybackVerdict::Ended
        );
    }

    #[test]
    fn eof_far_from_the_duration_is_a_dropout_not_an_end() {
        // A stream cut after a seek reports EOF at a fraction of the runtime.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: Some(120.0),
                duration: Some(600.0),
                ..playing_movie()
            }),
            PlaybackVerdict::Dropped
        );
    }

    #[test]
    fn eof_while_a_seek_settles_is_left_to_the_poll_tick() {
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: Some(120.0),
                duration: Some(600.0),
                seek_in_flight: true,
                ..playing_movie()
            }),
            PlaybackVerdict::Undecided
        );
    }

    #[test]
    fn eof_without_a_known_duration_keeps_advancing() {
        // Live or indeterminate sources have nothing to compare against, so the
        // old behaviour (trust mpv) is preserved.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: Some(120.0),
                duration: None,
                ..playing_movie()
            }),
            PlaybackVerdict::Ended
        );
    }

    #[test]
    fn seek_settle_window_closes_after_the_configured_delay() {
        let now = Instant::now();
        assert!(seek_is_in_flight(Some(now - SEEK_SETTLE_WINDOW / 2), now));
        assert!(!seek_is_in_flight(
            Some(now - SEEK_SETTLE_WINDOW - Duration::from_millis(1)),
            now
        ));
        assert!(!seek_is_in_flight(None, now));
    }

    #[test]
    fn stale_eof_after_seek_settle_window_drops_instead_of_ending_mid_movie() {
        // Seek to the middle of a 20-minute film: while the settle window is
        // open EOF stays Undecided; once the window closes a stale EOF far from
        // the end must trigger recovery (Dropped), never Ended.
        let during_seek = PlaybackObservation {
            eof_reached: true,
            position: Some(600.0),
            duration: Some(1200.0),
            seek_in_flight: true,
            ..playing_movie()
        };
        assert_eq!(
            classify_playback_observation(during_seek),
            PlaybackVerdict::Undecided
        );
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                seek_in_flight: false,
                ..during_seek
            }),
            PlaybackVerdict::Dropped
        );
    }

    #[test]
    fn eof_at_position_zero_for_long_film_is_dropped_but_none_ends() {
        // Documents why losing the tracked position to `None` is dangerous:
        // `Some(0.0)` correctly yields Dropped, while `None` yields Ended once no
        // seek is settling (see `eof_without_a_position_while_a_seek_settles...`).
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: Some(0.0),
                duration: Some(1200.0),
                ..playing_movie()
            }),
            PlaybackVerdict::Dropped
        );
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: None,
                duration: Some(1200.0),
                ..playing_movie()
            }),
            PlaybackVerdict::Ended
        );
    }

    #[test]
    fn short_film_mid_movie_eof_hits_min_mismatch_floor() {
        // Current contract: `END_OF_FILE_MIN_MISMATCH` is 60 s, so for a 120 s
        // film an EOF at exactly 60 s is classified as Ended.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: Some(60.0),
                duration: Some(120.0),
                ..playing_movie()
            }),
            PlaybackVerdict::Ended
        );
    }

    #[test]
    fn eof_without_a_position_while_a_seek_settles_waits_instead_of_ending() {
        // A reopen releases `time-pos`; with no mirrored position to fall back on,
        // the classifier has to wait for the settle window instead of ending a
        // 20-minute film at the offset mpv happened to tear the demuxer down at.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: None,
                duration: Some(1200.0),
                seek_in_flight: true,
                ..playing_movie()
            }),
            PlaybackVerdict::Undecided
        );
        // The same reading once the window has closed still ends the movie, so a
        // source that really is over keeps advancing.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: None,
                duration: Some(1200.0),
                seek_in_flight: false,
                ..playing_movie()
            }),
            PlaybackVerdict::Ended
        );
        // An indeterminate length has no end to compare against either, so it too
        // waits while a seek settles and advances afterwards.
        assert_eq!(
            classify_playback_observation(PlaybackObservation {
                eof_reached: true,
                position: None,
                duration: None,
                seek_in_flight: true,
                ..playing_movie()
            }),
            PlaybackVerdict::Undecided
        );
    }
}
