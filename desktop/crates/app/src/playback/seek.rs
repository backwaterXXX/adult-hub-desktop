//! Pure seek intent coordination for the desktop player.
//!
//! Repeated relative seeks are accumulated from the target the viewer already
//! chose, not from libmpv's delayed `time-pos`. The first seek of a burst is
//! sent immediately; later intents in the same burst replace the pending target
//! and one trailing seek is committed after a short quiet window. An absolute
//! seek (timeline release or handoff) cancels the burst and commits once.

use std::time::{Duration, Instant};

pub(crate) const SEEK_TRAILING_QUIET_MS: u64 = 160;
const SEEK_REPEAT_WINDOW: Duration = Duration::from_secs(1);
const MAX_SEEK_STEP_SECONDS: i32 = 60;
const SEEK_PREVIEW_REACH_TOLERANCE: f64 = 0.75;
const SEEK_PREVIEW_TIMEOUT: Duration = Duration::from_secs(8);
/// Longest an open burst may keep asserting a target whose trailing commit a
/// recovery reopen is holding back. A reopen settles in one `EndFile`, so a
/// burst still owed after this much time has no commit left to wait for.
const SEEK_BURST_HOLD_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SeekOutcome {
    pub target: f64,
    pub signed_delta: f64,
    /// True only for the first intent of a burst that actually moved the target.
    pub send: bool,
    /// Invalidates an older quiet-window timer.
    pub token: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum QuietOutcome {
    Idle,
    Issue(f64),
    Reschedule(Duration),
}

#[derive(Debug, Default)]
pub(crate) struct SeekCoordinator {
    generation: u64,
    timer_token: u64,
    burst_open: bool,
    pending_target: Option<f64>,
    preview_target: Option<f64>,
    preview_started_at: Option<Instant>,
    last_intent_at: Option<Instant>,
    last_issued_target: Option<f64>,
    last_player_position: Option<f64>,
    repeat_direction: i32,
    repeat_base_step: i32,
    repeat_next_step: i32,
    repeat_last_at: Option<Instant>,
}

impl SeekCoordinator {
    fn clear_state(&mut self) {
        self.timer_token = self.timer_token.wrapping_add(1);
        self.burst_open = false;
        self.pending_target = None;
        self.preview_target = None;
        self.preview_started_at = None;
        self.last_intent_at = None;
        self.last_issued_target = None;
        self.last_player_position = None;
        self.repeat_direction = 0;
        self.repeat_base_step = 0;
        self.repeat_next_step = 0;
        self.repeat_last_at = None;
    }

    fn sync_generation(&mut self, generation: u64) {
        if self.generation != 0 && self.generation != generation {
            self.clear_state();
        }
        self.generation = generation;
    }

    fn bump_token(&mut self) -> u64 {
        self.timer_token = self.timer_token.wrapping_add(1);
        self.timer_token
    }

    fn accelerated_step_seconds(
        &mut self,
        direction: i32,
        base_step_seconds: i32,
        now: Instant,
    ) -> i32 {
        let is_repeat = self.repeat_direction == direction
            && self.repeat_base_step == base_step_seconds
            && self
                .repeat_last_at
                .is_some_and(|last| now.saturating_duration_since(last) <= SEEK_REPEAT_WINDOW);
        let step = if is_repeat {
            self.repeat_next_step.max(base_step_seconds)
        } else {
            base_step_seconds
        };
        self.repeat_direction = direction;
        self.repeat_base_step = base_step_seconds;
        self.repeat_next_step = (step + base_step_seconds).min(MAX_SEEK_STEP_SECONDS);
        self.repeat_last_at = Some(now);
        step
    }

    fn relative_target(
        &mut self,
        delta: f64,
        signed_delta: f64,
        duration: f64,
        player_position: f64,
        now: Instant,
    ) -> SeekOutcome {
        let anchor = self.preview_target.unwrap_or(player_position);
        let target = clamp_position(anchor + delta, duration);
        let moved = (target - anchor).abs() > 0.0001;
        let token = self.bump_token();
        self.preview_target = Some(target);
        self.preview_started_at = Some(now);
        self.last_intent_at = Some(now);
        if self.burst_open {
            self.pending_target = Some(target);
            SeekOutcome {
                target,
                signed_delta,
                send: false,
                token,
            }
        } else {
            self.burst_open = true;
            self.pending_target = None;
            if moved {
                self.last_issued_target = Some(target);
            }
            SeekOutcome {
                target,
                signed_delta,
                send: moved,
                token,
            }
        }
    }

    /// Records an accelerated or fixed-step relative seek intent.
    pub(crate) fn seek_relative(
        &mut self,
        direction: i32,
        base_step_seconds: i32,
        accelerate: bool,
        duration: f64,
        player_position: f64,
        now: Instant,
        generation: u64,
    ) -> Option<SeekOutcome> {
        if !matches!(direction, -1 | 1) || base_step_seconds < 1 {
            return None;
        }
        self.sync_generation(generation);
        let base_step_seconds = base_step_seconds.clamp(1, MAX_SEEK_STEP_SECONDS);
        let step = if accelerate {
            self.accelerated_step_seconds(direction, base_step_seconds, now)
        } else {
            base_step_seconds
        };
        let delta = f64::from(direction * step);
        Some(self.relative_target(delta, delta, duration, player_position, now))
    }

    /// Records a fixed relative seek (for example the bracket shortcuts).
    pub(crate) fn seek_relative_fixed(
        &mut self,
        seconds: f64,
        duration: f64,
        player_position: f64,
        now: Instant,
        generation: u64,
    ) -> Option<SeekOutcome> {
        if !seconds.is_finite() || seconds == 0.0 {
            return None;
        }
        self.sync_generation(generation);
        Some(self.relative_target(seconds, seconds, duration, player_position, now))
    }

    /// Cancels a relative burst and commits one absolute target immediately.
    pub(crate) fn seek_absolute(
        &mut self,
        seconds: f64,
        duration: f64,
        now: Instant,
        generation: u64,
    ) -> f64 {
        self.sync_generation(generation);
        let target = clamp_position(seconds, duration);
        self.timer_token = self.timer_token.wrapping_add(1);
        self.burst_open = false;
        self.pending_target = None;
        self.last_intent_at = None;
        self.last_issued_target = Some(target);
        self.last_player_position = None;
        self.preview_target = Some(target);
        self.preview_started_at = Some(now);
        self.repeat_direction = 0;
        self.repeat_base_step = 0;
        self.repeat_next_step = 0;
        self.repeat_last_at = None;
        target
    }

    /// Called when the burst's quiet timer expires.
    pub(crate) fn close_burst(
        &mut self,
        token: u64,
        now: Instant,
        generation: u64,
    ) -> QuietOutcome {
        if self.generation != 0 && self.generation != generation {
            self.clear_state();
            self.generation = generation;
            return QuietOutcome::Idle;
        }
        if token != self.timer_token || !self.burst_open {
            return QuietOutcome::Idle;
        }
        let elapsed = self
            .last_intent_at
            .map_or(Duration::MAX, |last| now.saturating_duration_since(last));
        let quiet = Duration::from_millis(SEEK_TRAILING_QUIET_MS);
        if elapsed < quiet {
            return QuietOutcome::Reschedule(quiet - elapsed);
        }
        self.burst_open = false;
        self.last_intent_at = None;
        if let Some(target) = self.pending_target.take() {
            let should_issue = self
                .last_issued_target
                .is_none_or(|last| (last - target).abs() > 0.001);
            if should_issue {
                self.last_issued_target = Some(target);
                self.preview_started_at = Some(now);
                return QuietOutcome::Issue(target);
            }
        }
        QuietOutcome::Idle
    }

    /// True once an open burst has been holding an uncommitted target past
    /// `SEEK_BURST_HOLD_LIMIT`, measured from the intent that set it. The quiet
    /// timer defers its commit while `reopen_pending` stands, and the polling
    /// loop reads the same target back into every recovery reopen, so an
    /// unsettled burst would otherwise pin the shown position — and the resume
    /// position of every later retry — indefinitely.
    pub(crate) fn burst_hold_expired(&self, now: Instant) -> bool {
        let commit_owed = self.burst_open && self.pending_target.is_some();
        commit_owed
            && self.preview_started_at.is_some_and(|started| {
                now.saturating_duration_since(started) >= SEEK_BURST_HOLD_LIMIT
            })
    }

    /// Returns true while the UI should keep showing the requested target.
    pub(crate) fn on_player_position(
        &mut self,
        position: Option<f64>,
        mpv_seeking: bool,
        now: Instant,
        generation: u64,
    ) -> bool {
        if self.generation != 0 && self.generation != generation {
            self.clear_state();
            self.generation = generation;
            return false;
        }
        let Some(preview) = self.preview_target else {
            return false;
        };
        if self.burst_open && self.pending_target.is_some() {
            self.last_player_position = position;
            if !self.burst_hold_expired(now) {
                return true;
            }
            // A fresh intent re-arms the preview, so only the owed target is
            // given up here; the burst itself is retired by whichever path
            // stops waiting for the reopen.
            self.preview_target = None;
            self.preview_started_at = None;
            return false;
        }
        if mpv_seeking {
            self.last_player_position = position;
            return true;
        }
        let elapsed = self.preview_started_at.map_or(Duration::ZERO, |started| {
            now.saturating_duration_since(started)
        });
        let stale = elapsed >= SEEK_PREVIEW_TIMEOUT;
        if let Some(pos) = position {
            let near = (pos - preview).abs() <= SEEK_PREVIEW_REACH_TOLERANCE;
            let crossed = self.last_player_position.is_some_and(|previous| {
                if previous <= preview {
                    preview <= pos
                } else {
                    preview >= pos
                }
            });
            self.last_player_position = Some(pos);
            if near || crossed || stale {
                self.preview_target = None;
                self.preview_started_at = None;
                return false;
            }
        } else if stale {
            self.preview_target = None;
            self.preview_started_at = None;
            return false;
        }
        true
    }

    pub(crate) fn preview_target(&self) -> Option<f64> {
        self.preview_target
    }

    /// Clears every pending intent, preview and acceleration state.
    pub(crate) fn cancel_pending(&mut self) {
        self.clear_state();
    }
}

pub(crate) fn clamp_position(position: f64, duration: f64) -> f64 {
    if !position.is_finite() {
        return 0.0;
    }
    let lower = position.max(0.0);
    if duration.is_finite() && duration > 0.0 {
        lower.min(duration)
    } else {
        lower
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_click_is_immediate_and_single_click_has_no_trailing_duplicate() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let first = seek
            .seek_relative(1, 15, true, 600.0, 20.0, t0, 1)
            .expect("first intent");
        assert_eq!(first.target, 35.0);
        assert_eq!(first.signed_delta, 15.0);
        assert!(first.send);
        assert_eq!(
            seek.close_burst(first.token, t0 + Duration::from_millis(160), 1),
            QuietOutcome::Idle
        );
        assert_eq!(seek.preview_target(), Some(35.0));
        assert!(!seek.on_player_position(Some(35.0), false, t0 + Duration::from_millis(300), 1));
        assert_eq!(seek.preview_target(), None);
    }

    #[test]
    fn five_clicks_at_120ms_keep_accelerated_sum_and_issue_one_trailing_target() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let mut last = seek
            .seek_relative(1, 15, true, 600.0, 10.0, t0, 1)
            .expect("first intent");
        assert!(last.send);
        assert_eq!(last.target, 25.0);
        for click in 1..=4u64 {
            let now = t0 + Duration::from_millis(120 * click);
            let outcome = seek
                .seek_relative(1, 15, true, 600.0, 10.0, now, 1)
                .expect("repeat intent");
            assert!(!outcome.send);
            last = outcome;
        }
        assert_eq!(last.target, 220.0);
        let at_last = t0 + Duration::from_millis(480);
        assert!(matches!(
            seek.close_burst(last.token, at_last + Duration::from_millis(40), 1),
            QuietOutcome::Reschedule(_)
        ));
        assert_eq!(
            seek.close_burst(last.token, at_last + Duration::from_millis(160), 1),
            QuietOutcome::Issue(220.0)
        );
        assert_eq!(seek.preview_target(), Some(220.0));
    }

    #[test]
    fn direction_change_resets_acceleration_but_keeps_preview_anchor() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let a = seek
            .seek_relative(1, 15, true, 600.0, 100.0, t0, 1)
            .unwrap();
        assert_eq!(a.target, 115.0);
        let b = seek
            .seek_relative(
                -1,
                15,
                true,
                600.0,
                100.0,
                t0 + Duration::from_millis(120),
                1,
            )
            .unwrap();
        assert_eq!(b.signed_delta, -15.0);
        assert_eq!(b.target, 100.0);
        assert_eq!(
            seek.close_burst(b.token, t0 + Duration::from_millis(280), 1),
            QuietOutcome::Issue(100.0)
        );
    }

    #[test]
    fn absolute_seek_cancels_pending_burst_and_clamps_to_duration() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let first = seek.seek_relative(1, 15, true, 100.0, 10.0, t0, 1).unwrap();
        let pending = seek
            .seek_relative(1, 15, true, 100.0, 10.0, t0 + Duration::from_millis(120), 1)
            .unwrap();
        assert_eq!(pending.target, 55.0);
        let target = seek.seek_absolute(250.0, 100.0, t0 + Duration::from_millis(400), 1);
        assert_eq!(target, 100.0);
        assert_eq!(seek.preview_target(), Some(100.0));
        assert!(!seek.on_player_position(Some(100.0), false, t0 + Duration::from_millis(450), 1));
        assert_eq!(seek.preview_target(), None);
        // The timer of the original burst can no longer issue a trailing seek.
        assert_eq!(
            seek.close_burst(first.token, t0 + Duration::from_millis(900), 1),
            QuietOutcome::Idle
        );
    }

    #[test]
    fn bounds_prevent_negative_and_beyond_end_targets() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let left = seek
            .seek_relative(-1, 15, false, 100.0, 5.0, t0, 1)
            .unwrap();
        assert_eq!(left.target, 0.0);
        assert!(left.send);
        let right = seek.seek_absolute(100.0, 100.0, t0 + Duration::from_millis(200), 1);
        assert_eq!(right, 100.0);
        let beyond = seek
            .seek_relative(
                1,
                15,
                false,
                100.0,
                100.0,
                t0 + Duration::from_millis(400),
                1,
            )
            .unwrap();
        assert_eq!(beyond.target, 100.0);
        assert!(!beyond.send);
    }

    #[test]
    fn generation_change_drops_stale_burst_and_preview() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let first = seek.seek_relative(1, 15, true, 600.0, 20.0, t0, 1).unwrap();
        let pending = seek
            .seek_relative(1, 15, true, 600.0, 20.0, t0 + Duration::from_millis(120), 1)
            .unwrap();
        assert_eq!(
            seek.close_burst(pending.token, t0 + Duration::from_millis(400), 2),
            QuietOutcome::Idle
        );
        assert_eq!(seek.preview_target(), None);
        assert!(!seek.on_player_position(Some(50.0), false, t0 + Duration::from_millis(450), 2));
        let next = seek
            .seek_relative(
                1,
                15,
                false,
                600.0,
                50.0,
                t0 + Duration::from_millis(500),
                2,
            )
            .unwrap();
        assert_eq!(next.target, 65.0);
        assert!(next.send);
        assert_eq!(
            seek.close_burst(first.token, t0 + Duration::from_millis(700), 2),
            QuietOutcome::Idle
        );
    }

    #[test]
    fn pending_preview_is_not_overwritten_by_slow_player_position() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let first = seek.seek_relative(1, 15, true, 600.0, 20.0, t0, 1).unwrap();
        let second = seek
            .seek_relative(1, 15, true, 600.0, 20.0, t0 + Duration::from_millis(120), 1)
            .unwrap();
        assert!(seek.on_player_position(Some(20.0), false, t0 + Duration::from_millis(200), 1));
        assert_eq!(seek.preview_target(), Some(second.target));
        assert_eq!(
            seek.close_burst(first.token, t0 + Duration::from_millis(250), 1),
            QuietOutcome::Idle
        );
        assert_eq!(
            seek.close_burst(second.token, t0 + Duration::from_millis(280), 1),
            QuietOutcome::Issue(second.target)
        );
    }

    /// Two seeks issued in the same quiet window, both from 45:00 of a
    /// one-hour film: the first goes to the player straight away, the second
    /// only ever becomes the single trailing commit, and no timer that a newer
    /// intent invalidated may put anything on the wire.
    #[test]
    fn two_seeks_in_one_window_commit_once_and_leave_one_target_for_recovery() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let first = seek
            .seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 3)
            .expect("first intent");
        assert!(first.send, "the first intent of a burst is never queued");
        assert_eq!(first.target, 2760.0);

        let second = seek
            .seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 3)
            .expect("second intent");
        assert!(!second.send, "the second intent rides the trailing commit");
        assert_eq!(second.target, 2820.0);

        assert_eq!(
            seek.close_burst(first.token, t0 + Duration::from_millis(200), 3),
            QuietOutcome::Idle,
            "the timer of the superseded intent must stay silent"
        );
        assert_eq!(
            seek.close_burst(second.token, t0 + Duration::from_millis(200), 3),
            QuietOutcome::Issue(2820.0)
        );
        assert_eq!(
            seek.close_burst(second.token, t0 + Duration::from_millis(400), 3),
            QuietOutcome::Idle,
            "one burst commits once"
        );
        assert_eq!(
            seek.preview_target(),
            Some(2820.0),
            "the unlanded target is what the recovery paths resume from"
        );
    }

    #[test]
    fn the_preview_stands_while_mpv_is_still_seeking_and_retires_once_it_lands() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        assert_eq!(seek.seek_absolute(2760.0, 3600.0, t0, 5), 2760.0);

        // libmpv tore the demuxer down and still reports 45:00: the UI keeps
        // answering for 46:00, and so does every position a reopen may pick.
        assert!(seek.on_player_position(Some(2700.0), true, t0 + Duration::from_millis(100), 5));
        assert_eq!(seek.preview_target(), Some(2760.0));

        // The first reading at the target ends the pretence, so a later drop
        // resumes from the player's own clock instead of a stale target.
        assert!(!seek.on_player_position(Some(2759.6), false, t0 + Duration::from_millis(900), 5));
        assert_eq!(seek.preview_target(), None);
    }

    /// A recovery reopen that reports neither `EndFile` nor a failure used to
    /// hold the trailing commit open forever, and the open burst returned
    /// before `SEEK_PREVIEW_TIMEOUT` was ever consulted — so the target every
    /// recovery reopen inherits never retired. The hold is bounded now: giving
    /// the claim up is what stops the panel and the retry path from answering
    /// for a position nobody is waiting for.
    #[test]
    fn an_unsettled_reopen_gives_up_the_held_target_once_the_hold_limit_passes() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let first = seek
            .seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 7)
            .expect("first intent");
        let owed = seek
            .seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 7)
            .expect("second intent");
        assert_eq!(owed.target, 2820.0);
        assert_eq!(
            seek.close_burst(first.token, t0 + Duration::from_millis(400), 7),
            QuietOutcome::Idle,
            "the superseded timer stays silent"
        );

        // While a reopen is still plausible, the 45:00 mirror is ignored.
        let held = t0 + Duration::from_secs(29);
        assert!(!seek.burst_hold_expired(held));
        assert!(seek.on_player_position(Some(2700.0), false, held, 7));
        assert_eq!(seek.preview_target(), Some(2820.0));

        // Past the ceiling the claim retires: the panel shows the player clock
        // and `pick_retry_position` falls back to the mirrored position.
        let expired = t0 + Duration::from_secs(30);
        assert!(seek.burst_hold_expired(expired));
        assert!(!seek.on_player_position(Some(2700.0), false, expired, 7));
        assert_eq!(seek.preview_target(), None);
    }

    /// Retiring the claim must not cost a viewer who is still seeking: a fresh
    /// intent after the ceiling opens a hold on its own target.
    #[test]
    fn a_seek_that_arrives_after_the_hold_limit_holds_a_fresh_target_again() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        seek.seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 9)
            .expect("first intent");
        seek.seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 9)
            .expect("second intent");
        let expired = t0 + Duration::from_secs(31);
        assert!(!seek.on_player_position(Some(2700.0), false, expired, 9));
        assert_eq!(seek.preview_target(), None);

        let click = seek
            .seek_relative_fixed(60.0, 3600.0, 2700.0, expired, 9)
            .expect("rearmed intent");
        // With the phantom target gone the new step anchors on the player's own
        // reading instead of compounding a target nobody is holding anymore.
        assert_eq!(click.target, 2760.0);
        assert!(
            seek.on_player_position(Some(2700.0), false, expired + Duration::from_secs(3), 9),
            "a viewer who is still seeking keeps their preview"
        );
        assert_eq!(seek.preview_target(), Some(2760.0));
    }

    /// The ceiling bounds a *deferred* commit only: once the trailing seek is on
    /// the wire its preview retires on the reach/timeout rules, and the reopen
    /// hold must not pre-empt that.
    #[test]
    fn a_committed_trailing_seek_is_not_bound_by_the_reopen_hold() {
        let t0 = Instant::now();
        let mut seek = SeekCoordinator::default();
        let first = seek
            .seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 11)
            .expect("first intent");
        let second = seek
            .seek_relative_fixed(60.0, 3600.0, 2700.0, t0, 11)
            .expect("second intent");
        assert_eq!(
            seek.close_burst(second.token, t0 + Duration::from_millis(400), 11),
            QuietOutcome::Issue(2820.0)
        );
        assert!(!seek.burst_hold_expired(t0 + Duration::from_secs(600)));
        assert_eq!(
            seek.close_burst(first.token, t0 + Duration::from_millis(600), 11),
            QuietOutcome::Idle
        );
        assert!(seek.on_player_position(Some(2700.0), true, t0 + Duration::from_millis(700), 11));
        assert!(!seek.on_player_position(Some(2819.8), false, t0 + Duration::from_millis(900), 11));
        assert_eq!(seek.preview_target(), None);
    }
}
