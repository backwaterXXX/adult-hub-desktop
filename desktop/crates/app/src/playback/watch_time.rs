//! Active watching time and first-frame latency for one playback session.
//!
//! `PlaybackStats` counts stalls and seek resumes; it never says how long the
//! picture was on screen nor when it first appeared. Those two numbers are what
//! the backend needs and does not get from desktop today: `first_frame_ms` is
//! the start latency, and `playback_duration_ms` is the only denominator
//! `compute_stalls_per_hour` accepts (it answers `None` below 1 000 ms).
//!
//! Both are therefore measured from wall-clock intervals the poll tick really
//! observed, never derived from a cumulative counter: `total_stalled_duration_secs`
//! and `position` are totals, and reading a total twice — or reading a media
//! position across a seek — would count the same seconds again.
//!
//! Every rule here is a pure function of the instant and what the tick saw, so
//! the tests drive it with a clock of their own.

use std::time::{Duration, Instant};

/// Bounds the backend publishes for these columns (`resolver/desktop_api.py`,
/// 0.8.23). A value outside them rejects the whole report, so the client clamps
/// instead of losing the session.
pub(crate) const FIRST_FRAME_MS_LIMIT: u64 = 3_600_000;
pub(crate) const WATCHED_MS_LIMIT: u64 = 86_400_000;

/// The poll tick runs every 100 ms, so an interval much wider than that means
/// the loop did not run at all — the process was suspended or the window
/// minimised. Wall time the app never observed is not watching time.
pub(crate) const UNOBSERVED_GAP: Duration = Duration::from_millis(1_000);

/// What one poll tick can say about the picture, as plain facts with no timing
/// of their own so the caller decides what each one meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct WatchInput {
    /// mpv still holds this movie.
    pub media_loaded: bool,
    /// A frame of this movie reached the screen: dimensions known, not idle.
    pub presented: bool,
    /// The user paused, or mpv went idle with no seek settling.
    pub paused: bool,
    /// mpv stopped feeding the decoder to refill the buffer.
    pub buffering: bool,
    /// A seek command is still settling.
    pub seeking: bool,
    /// The window is hidden, minimised, or behind another one.
    pub in_background: bool,
}

impl WatchInput {
    /// The only state that earns watch time: this movie is moving on screen in a
    /// window the user is looking at. Buffered-but-not-yet-shown, paused, seeking
    /// and background intervals are all excluded, so the number stays comparable
    /// with the seconds the player already reports as stalls.
    pub(crate) fn is_watching(self) -> bool {
        self.media_loaded
            && self.presented
            && !(self.paused || self.buffering || self.seeking || self.in_background)
    }
}

/// One tick, remembered so the next one can say what the interval between them
/// was worth.
#[derive(Debug, Clone, Copy)]
struct ObservedTick {
    at: Instant,
    watching: bool,
}

/// Measurements of the current playback session.
#[derive(Debug, Default)]
pub(crate) struct WatchTimeline {
    /// The load whose first frame is still awaited.
    pending_load: Option<Instant>,
    first_frame_ms: Option<u64>,
    /// The last tick that advanced the clock; `None` before the first one.
    last_tick: Option<ObservedTick>,
    watched: Duration,
    ticks: u32,
}

impl WatchTimeline {
    /// Starts measuring the movie that is about to load, from `now`.
    ///
    /// Called wherever the once-per-session report guard is cleared, so a film
    /// change cannot hand the next session the previous one's numbers.
    pub(crate) fn begin_session(&mut self, now: Instant) {
        *self = Self {
            last_tick: Some(ObservedTick {
                at: now,
                watching: false,
            }),
            ..Default::default()
        };
    }

    /// Accounts for one poll tick. `load` is the instant mpv was told to open the
    /// file it is now playing.
    pub(crate) fn observe(&mut self, now: Instant, input: WatchInput, load: Option<Instant>) {
        self.ticks = self.ticks.saturating_add(1);
        self.credit_interval_ending_at(now, input.is_watching());
        self.note_load(load);
        if input.presented {
            self.note_first_frame(now);
        }
    }

    /// Credits the interval that just ended, then moves the anchor to `now`.
    ///
    /// The state that decides is the *previous* tick's, because each tick closes
    /// the stretch of time that started with it. Intervals are therefore disjoint
    /// and a repeated sample of the same instant closes a zero-length one.
    fn credit_interval_ending_at(&mut self, now: Instant, watching: bool) {
        let Some(previous) = self.last_tick else {
            self.last_tick = Some(ObservedTick { at: now, watching });
            return;
        };
        let Some(gap) = now.checked_duration_since(previous.at) else {
            // An older or duplicate sample: nothing new happened, and moving the
            // anchor backwards would let the same seconds be counted twice.
            return;
        };
        if previous.watching && gap <= UNOBSERVED_GAP {
            self.watched += gap;
        }
        self.last_tick = Some(ObservedTick { at: now, watching });
    }

    /// Tracks the load the first frame is awaited from. A retry re-arms the wait
    /// while nothing has been shown yet, so the number stays "time until the
    /// picture appeared" rather than "time until the last reload".
    fn note_load(&mut self, load: Option<Instant>) {
        if self.first_frame_ms.is_none() {
            self.pending_load = load;
        }
    }

    fn note_first_frame(&mut self, now: Instant) {
        if self.first_frame_ms.is_some() {
            return;
        }
        let Some(loaded) = self.pending_load else {
            return;
        };
        // A tick taken before the load it belongs to measures nothing.
        let Some(waited) = now.checked_duration_since(loaded) else {
            self.pending_load = None;
            return;
        };
        self.first_frame_ms = Some((waited.as_millis() as u64).min(FIRST_FRAME_MS_LIMIT));
    }

    /// `None` until a frame of this movie has been seen: a session that never
    /// started has no start latency, and zero would be a fabrication.
    pub(crate) fn first_frame_ms(&self) -> Option<u64> {
        self.first_frame_ms
    }

    /// `None` when no tick was ever observed for this session. Once ticks exist a
    /// genuine `Some(0)` is honest: a movie that was never on screen for a second
    /// was not watched for a second.
    pub(crate) fn watched_duration_ms(&self) -> Option<u64> {
        (self.ticks > 0).then(|| (self.watched.as_millis() as u64).min(WATCHED_MS_LIMIT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock the test owns: every instant is an offset from one base, so a
    /// sequence of ticks is exactly the timeline it claims to be.
    struct FakeClock {
        base: Instant,
    }

    impl FakeClock {
        fn new() -> Self {
            Self {
                base: Instant::now(),
            }
        }

        fn at(&self, millis: u64) -> Instant {
            self.base + Duration::from_millis(millis)
        }
    }

    fn watching() -> WatchInput {
        WatchInput {
            media_loaded: true,
            presented: true,
            ..Default::default()
        }
    }

    fn loaded_only() -> WatchInput {
        WatchInput {
            media_loaded: true,
            ..Default::default()
        }
    }

    /// Observes `count` ticks `step` milliseconds apart from `from`, returning the
    /// instant of the last one.
    fn feed(
        timeline: &mut WatchTimeline,
        clock: &FakeClock,
        from: u64,
        count: u64,
        step: u64,
        input: WatchInput,
        load: Option<Instant>,
    ) -> u64 {
        for index in 0..count {
            let at = from + index * step;
            timeline.observe(clock.at(at), input, load);
        }
        from + count.saturating_sub(1) * step
    }

    #[test]
    fn only_a_moving_picture_in_a_visible_window_is_watching() {
        assert!(watching().is_watching());
        for excluded in [
            "paused",
            "buffering",
            "seeking",
            "in_background",
            "presented",
            "media_loaded",
        ] {
            let mut input = watching();
            match excluded {
                "paused" => input.paused = true,
                "buffering" => input.buffering = true,
                "seeking" => input.seeking = true,
                "in_background" => input.in_background = true,
                "presented" => input.presented = false,
                _ => input.media_loaded = false,
            }
            assert!(!input.is_watching(), "{excluded} must not count");
        }
    }

    /// Each tick closes the interval that started with it, so `n` ticks n steps
    /// apart are worth `n - 1` steps: the stretch before the first watching tick
    /// belongs to whatever state preceded it.
    #[test]
    fn watching_seconds_are_the_ticks_that_were_worth_a_picture() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        let ticks = 31;
        feed(&mut timeline, &clock, 100, ticks, 100, watching(), None);

        assert_eq!(
            timeline.watched_duration_ms(),
            Some((ticks - 1) * 100),
            "31 ticks a hundred milliseconds apart are 3 seconds of picture"
        );
    }

    #[test]
    fn a_paused_picture_stops_the_clock_until_it_moves_again() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        feed(&mut timeline, &clock, 100, 3, 100, watching(), None);
        // 100 → 200 → 300 credited: 200 ms, and the tick at 300 is still watching.
        let mut paused = watching();
        paused.paused = true;
        // The user pauses at 400 and stays paused through 900.
        feed(&mut timeline, &clock, 400, 6, 100, paused, None);
        assert_eq!(
            timeline.watched_duration_ms(),
            Some(300),
            "the watched second that ended when the pause was seen still counts"
        );

        // Back to a moving picture from 1000.
        let last = feed(&mut timeline, &clock, 1000, 4, 100, watching(), None);
        assert_eq!(last, 1300);
        assert_eq!(timeline.watched_duration_ms(), Some(600));
    }

    #[test]
    fn a_seek_and_a_buffering_wait_are_not_watched_time() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        feed(&mut timeline, &clock, 100, 3, 100, watching(), None);
        let mut seeking = watching();
        seeking.seeking = true;
        feed(&mut timeline, &clock, 400, 20, 100, seeking, None);
        let mut buffering = watching();
        buffering.buffering = true;
        feed(&mut timeline, &clock, 2_400, 20, 100, buffering, None);
        assert_eq!(
            timeline.watched_duration_ms(),
            Some(300),
            "the watched stretch that ended when the seek was seen counts, the 2 s of \
             seeking and the 2 s of buffering do not"
        );

        feed(&mut timeline, &clock, 4_400, 2, 100, watching(), None);
        assert_eq!(timeline.watched_duration_ms(), Some(400));
    }

    #[test]
    fn time_while_the_window_is_in_the_background_is_not_watched() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        feed(&mut timeline, &clock, 100, 3, 100, watching(), None);
        let mut hidden = watching();
        hidden.in_background = true;
        // Forty seconds behind another window: the movie kept decoding, the user
        // was not watching it.
        feed(&mut timeline, &clock, 400, 400, 100, hidden, None);
        assert_eq!(timeline.watched_duration_ms(), Some(300));

        feed(&mut timeline, &clock, 40_400, 3, 100, watching(), None);
        assert_eq!(timeline.watched_duration_ms(), Some(500));
    }

    #[test]
    fn a_sample_read_twice_adds_nothing() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));
        timeline.observe(clock.at(100), watching(), None);

        // The same instant replayed — a report path and a poll path observing one
        // tick — must not double the total.
        for _ in 0..5 {
            timeline.observe(clock.at(100), watching(), None);
        }
        assert_eq!(timeline.watched_duration_ms(), Some(0));

        timeline.observe(clock.at(200), watching(), None);
        assert_eq!(timeline.watched_duration_ms(), Some(100));

        // An older sample cannot rewind the anchor and re-open closed seconds.
        timeline.observe(clock.at(150), watching(), None);
        assert_eq!(timeline.watched_duration_ms(), Some(100));
    }

    #[test]
    fn a_gap_the_loop_never_ran_through_is_not_credited() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));
        feed(&mut timeline, &clock, 100, 2, 100, watching(), None);
        assert_eq!(timeline.watched_duration_ms(), Some(100));

        // Suspended, or minimised with the event loop starved: 90 seconds the app
        // never observed, so the number must not claim them as watching.
        timeline.observe(clock.at(90_200), watching(), None);
        assert_eq!(timeline.watched_duration_ms(), Some(100));

        // From the resumed tick the clock runs again.
        timeline.observe(clock.at(90_300), watching(), None);
        assert_eq!(timeline.watched_duration_ms(), Some(200));
    }

    #[test]
    fn a_cumulative_counter_read_twice_is_not_a_duration() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));
        feed(&mut timeline, &clock, 100, 11, 100, watching(), None);
        let first_read = timeline.watched_duration_ms();

        // Two report triggers of one session (end of file and a navigation in the
        // same tick) reading the timeline must agree, not add up.
        assert_eq!(timeline.watched_duration_ms(), first_read);
        assert_eq!(timeline.watched_duration_ms(), first_read);
        assert_eq!(first_read, Some(1_000));
    }

    #[test]
    fn the_first_frame_is_the_wait_from_the_load_to_a_picture() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        feed(
            &mut timeline,
            &clock,
            100,
            12,
            100,
            loaded_only(),
            Some(clock.at(0)),
        );
        assert_eq!(
            timeline.first_frame_ms(),
            None,
            "no frame yet means no latency, not zero"
        );

        timeline.observe(clock.at(1_400), watching(), Some(clock.at(0)));
        assert_eq!(timeline.first_frame_ms(), Some(1_400));

        // A later reload cannot move a number that is already measured.
        timeline.observe(clock.at(2_000), watching(), Some(clock.at(1_900)));
        assert_eq!(timeline.first_frame_ms(), Some(1_400));
    }

    #[test]
    fn a_retry_before_any_frame_re_arms_the_wait() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        // The first attempt never produced a picture; the retry loaded at 10 s.
        feed(
            &mut timeline,
            &clock,
            100,
            99,
            100,
            loaded_only(),
            Some(clock.at(0)),
        );
        timeline.observe(
            clock.at(10_000),
            WatchInput::default(),
            Some(clock.at(10_000)),
        );
        assert_eq!(timeline.first_frame_ms(), None);

        timeline.observe(clock.at(10_600), watching(), Some(clock.at(10_000)));
        assert_eq!(
            timeline.first_frame_ms(),
            Some(600),
            "the latency belongs to the load that actually showed a frame"
        );
    }

    #[test]
    fn a_frame_from_before_its_load_measures_nothing() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        // A tick ordered before the load it is paired with: a negative wait has no
        // meaning, so the sample is dropped rather than sent as zero.
        timeline.observe(clock.at(100), watching(), Some(clock.at(500)));
        assert_eq!(timeline.first_frame_ms(), None);
    }

    #[test]
    fn a_session_that_never_reached_the_player_has_no_start_latency() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));

        // Load issued, mpv refused it: no frame, and the failure must not be
        // recorded as an instant start.
        feed(
            &mut timeline,
            &clock,
            100,
            20,
            100,
            WatchInput::default(),
            None,
        );
        assert_eq!(timeline.first_frame_ms(), None);
        assert_eq!(
            timeline.watched_duration_ms(),
            Some(0),
            "zero watched seconds is the truth here, and it is still a measurement"
        );
    }

    #[test]
    fn measured_values_stay_inside_the_backend_limits() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));
        let loaded = clock.at(0);

        // A day and a half of watched movie, fed as maximum-length intervals so the
        // stall rule never interferes: the total must not exceed the column bound.
        let mut at = 900_u64;
        for _ in 0..100_000 {
            timeline.observe(clock.at(at), watching(), Some(loaded));
            at += 900;
        }
        let claimed = timeline.watched_duration_ms().expect("measured");
        assert!(
            claimed <= WATCHED_MS_LIMIT,
            "{claimed} would be rejected by the backend"
        );
        assert_eq!(claimed, WATCHED_MS_LIMIT);

        let mut slow = WatchTimeline::default();
        slow.begin_session(clock.at(0));
        slow.observe(
            clock.at(FIRST_FRAME_MS_LIMIT + 60_000),
            watching(),
            Some(clock.at(0)),
        );
        assert_eq!(slow.first_frame_ms(), Some(FIRST_FRAME_MS_LIMIT));
    }

    #[test]
    fn a_session_that_was_never_observed_claims_no_duration() {
        let mut timeline = WatchTimeline::default();
        assert_eq!(timeline.watched_duration_ms(), None);
        assert_eq!(timeline.first_frame_ms(), None);
    }

    #[test]
    fn a_film_change_forgets_the_previous_session() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));
        feed(
            &mut timeline,
            &clock,
            100,
            3,
            100,
            watching(),
            Some(clock.at(0)),
        );
        assert_eq!(timeline.watched_duration_ms(), Some(200));
        assert_eq!(timeline.first_frame_ms(), Some(100));

        // The next title starts from nothing: no carried-over seconds, no
        // first frame from the previous movie.
        timeline.begin_session(clock.at(400));
        assert_eq!(timeline.watched_duration_ms(), None);
        assert_eq!(timeline.first_frame_ms(), None);

        timeline.observe(clock.at(500), watching(), Some(clock.at(400)));
        assert_eq!(
            timeline.watched_duration_ms(),
            Some(0),
            "the new session has been observed, and none of it is watched yet"
        );
        assert_eq!(timeline.first_frame_ms(), Some(100));

        timeline.observe(clock.at(600), watching(), Some(clock.at(400)));
        assert_eq!(timeline.watched_duration_ms(), Some(100));
    }

    #[test]
    fn closing_the_app_reads_every_second_counted_so_far() {
        let clock = FakeClock::new();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(clock.at(0));
        feed(
            &mut timeline,
            &clock,
            100,
            50,
            100,
            watching(),
            Some(clock.at(0)),
        );

        // The close path runs between two ticks: it must get the whole measured
        // stretch, and reading it twice must not change it.
        assert_eq!(timeline.watched_duration_ms(), Some(4_900));
        assert_eq!(timeline.first_frame_ms(), Some(100));
        assert_eq!(timeline.watched_duration_ms(), Some(4_900));
    }
}
