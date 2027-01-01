// SYNTHETIC offline model. No libmpv, no network, no real media: a deterministic
// byte-pipe that reproduces how the desktop player's five mpv buffer settings
// behave under a variable link, a keyboard seek burst and a rewind.
#![cfg(test)]

use super::buffer::BufferProfile;
use super::buffer_advice::{BufferAdvice, EffectiveBuffer, parse_mpv_bytes};

const TICK: f64 = 0.25;
/// mpv starts playback without `--cache-pause-initial`, so the first frame only
/// needs this much media in hand. Stalls are what `cache-pause-wait` governs.
const FIRST_PLAYABLE_SECS: f64 = 0.5;

#[derive(Debug, Clone, Copy)]
struct Policy {
    readahead_secs: f64,
    cache_secs: f64,
    max_bytes: f64,
    back_bytes: f64,
    pause_wait_secs: f64,
}

impl Policy {
    fn from_effective(e: &EffectiveBuffer) -> Policy {
        Policy {
            readahead_secs: e.demuxer_readahead_secs.parse().unwrap(),
            cache_secs: e.cache_secs.parse().unwrap(),
            max_bytes: parse_mpv_bytes(&e.demuxer_max_bytes).unwrap() as f64,
            back_bytes: parse_mpv_bytes(&e.demuxer_max_back_bytes).unwrap() as f64,
            pause_wait_secs: e.cache_pause_wait.parse().unwrap(),
        }
    }

    fn local(profile: BufferProfile) -> Policy {
        Policy::from_effective(&EffectiveBuffer::from_profile(profile))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    /// Absolute seek issued by the UI.
    Jump(f64),
}

#[derive(Debug, Clone)]
struct Scenario {
    label: &'static str,
    bitrate_bps: f64,
    /// (seconds of media at this link rate, link rate in bits per second)
    link: Vec<(f64, f64)>,
    /// (wall-clock seconds from start, action)
    actions: Vec<(f64, Action)>,
    watch_secs: f64,
}

impl Scenario {
    fn link_at(&self, t: f64) -> f64 {
        let mut elapsed = 0.0;
        for (span, rate) in &self.link {
            elapsed += span;
            if t < elapsed {
                return *rate;
            }
        }
        *self.link.last().map(|(_, r)| r).unwrap_or(&0.0)
    }
}

#[derive(Debug, Clone, Copy)]
struct Outcome {
    start_ms: f64,
    resume_avg_ms: f64,
    stall_ms: f64,
    /// Bytes that arrived and were dropped before playback.
    wasted_bytes: f64,
    /// Bytes the client stopped needing but the server would still push.
    abandoned_request_bytes: f64,
    peak_bytes: f64,
    played_secs: f64,
}

/// The windows mpv sizes the buffer against: media seconds, plus the byte rate.
#[derive(Debug, Clone, Copy)]
struct Bounds {
    /// Bytes per media second at the scenario's bitrate.
    bps: f64,
    forward_target: f64,
    retention_secs: f64,
    in_flight_cap: f64,
}

/// Everything the pipe tracks while the timeline advances.
#[derive(Debug, Clone, Copy)]
struct Sim {
    t: f64,
    pos: f64,
    /// Buffered media seconds at the playhead.
    ahead: f64,
    /// Retained media seconds before the playhead.
    behind: f64,
    /// Requested and not yet arrived, in media seconds.
    queued: f64,
    started_at: Option<f64>,
    waiting: bool,
    resume_total: f64,
    resumes: u32,
    stall_ms: f64,
    /// Bytes that arrived and were dropped before playback.
    wasted: f64,
    /// Bytes the client stopped needing but the server would still push.
    abandoned: f64,
    peak_bytes: f64,
}

impl Sim {
    /// One tick of the download side. mpv stops requesting once the window is
    /// full, so the pipe cannot outrun the target the way a raw download would.
    fn pump(&mut self, bounds: &Bounds, link_bps: f64) {
        let room = bounds.forward_target + bounds.in_flight_cap - (self.ahead + self.queued);
        let arrived = (link_bps / 8.0 / bounds.bps * TICK).min(room.max(0.0));
        self.queued += arrived;
        let to_buffer = self
            .queued
            .min((bounds.forward_target - self.ahead).max(0.0));
        self.queued -= to_buffer;
        self.ahead += to_buffer;
    }

    /// The picture-consuming half of a tick: waiting for the first frame, holding
    /// through a rebuffer, or moving the playhead forward.
    fn consume(&mut self, policy: &Policy, bounds: &Bounds) {
        if self.started_at.is_none() {
            if self.ahead >= FIRST_PLAYABLE_SECS.min(bounds.forward_target) {
                self.started_at = Some(self.t + TICK);
            }
            return;
        }
        if self.waiting {
            // mpv holds the picture until `cache-pause-wait` seconds are back.
            if self.ahead >= policy.pause_wait_secs.min(bounds.forward_target) {
                self.waiting = false;
            } else {
                self.stall_ms += TICK * 1000.0;
            }
            return;
        }
        let played = TICK.min(self.ahead);
        if played < TICK {
            self.stall_ms += (TICK - played) * 1000.0;
            self.waiting = true;
        }
        self.ahead -= played;
        self.pos += played;
        self.behind = (self.behind + played).min(bounds.retention_secs);
    }

    /// An absolute seek: served from retention when the rewind fits, otherwise a
    /// refetch that pays the resume threshold.
    fn apply_jump(&mut self, policy: &Policy, bounds: &Bounds, target: f64) {
        // Neither branch reads `waiting`, so clearing it first matches the
        // original order of the tick.
        self.waiting = false;
        self.resumes += 1;
        if target < self.pos && (self.pos - target) <= bounds.retention_secs {
            self.ahead += self.pos - target;
            self.pos = target;
            self.behind = 0.0; // 0 ms resume: the instant-seek counter
            return;
        }
        self.wasted += self.ahead * bounds.bps;
        self.abandoned += self.queued * bounds.bps;
        self.ahead = 0.0;
        self.queued = 0.0;
        self.behind = 0.0;
        self.pos = target;
        // Refetch at the new offset: pay for the resume threshold.
        self.resume_total += policy.pause_wait_secs.max(FIRST_PLAYABLE_SECS);
    }
}

fn run(policy: Policy, scenario: &Scenario) -> Outcome {
    let bps = scenario.bitrate_bps / 8.0; // bytes per media second
    let forward_target = policy
        .readahead_secs
        .min(policy.max_bytes / bps)
        .min(policy.cache_secs);
    let bounds = Bounds {
        bps,
        forward_target,
        retention_secs: (policy.back_bytes / bps).min(policy.cache_secs),
        // mpv keeps a bounded window in flight past the buffered target.
        in_flight_cap: forward_target.min(3.0),
    };

    let mut actions = scenario.actions.clone();
    actions.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let mut sim = Sim {
        t: 0.0,
        pos: 0.0,
        ahead: 0.0,
        behind: 0.0,
        queued: 0.0,
        started_at: None,
        waiting: false,
        resume_total: 0.0,
        resumes: 0,
        stall_ms: 0.0,
        wasted: 0.0,
        abandoned: 0.0,
        peak_bytes: 0.0,
    };
    let mut next = 0;

    while sim.t < scenario.watch_secs {
        let rate = scenario.link_at(sim.t);
        sim.pump(&bounds, rate);
        sim.consume(&policy, &bounds);
        if next < actions.len() && actions[next].0 <= sim.t {
            let action = actions[next].1;
            next += 1;
            match action {
                Action::Jump(target) => sim.apply_jump(&policy, &bounds, target),
            }
        }
        sim.peak_bytes = sim.peak_bytes.max((sim.ahead + sim.queued) * bounds.bps);
        sim.t += TICK;
    }

    if sim.started_at.is_none() {
        sim.stall_ms += scenario.watch_secs * 1000.0;
    }
    Outcome {
        start_ms: sim
            .started_at
            .map(|v| v * 1000.0)
            .unwrap_or(scenario.watch_secs * 1000.0),
        // Only a refetching jump adds to `resume_total`, so an instant-seek run and
        // a run without jumps both average to zero; `max(1)` guards the divisor.
        resume_avg_ms: sim.resume_total / sim.resumes.max(1) as f64 * 1000.0,
        stall_ms: sim.stall_ms,
        wasted_bytes: sim.wasted,
        abandoned_request_bytes: sim.abandoned,
        peak_bytes: sim.peak_bytes,
        played_secs: sim.pos,
    }
}

fn standard_ignoring_advice() -> Policy {
    // main: settings -> BufferProfile::Standard, the advice object is never read.
    Policy::local(BufferProfile::Standard)
}

/// The shipped path: the profile stays, the advice narrows the byte budget.
fn advice_applied(advice: &BufferAdvice, bitrate_bps: f64) -> Policy {
    Policy::from_effective(&advice.effective(BufferProfile::Standard, Some(bitrate_bps)))
}

/// Counter-case: adopting `recommended_profile` wholesale, which is what the
/// field invites. Kept so the model keeps showing what the fix refuses to do.
fn advice_adopts_profile(advice: &BufferAdvice, bitrate_bps: f64) -> Policy {
    let profile = match advice.reason.as_deref() {
        Some("memory_pressure") => BufferProfile::LowMemory,
        _ => BufferProfile::FastStart,
    };
    Policy::from_effective(&advice.effective(profile, Some(bitrate_bps)))
}

const PRESSURE: &str = r#"{
    "recommended_profile": "low_memory",
    "target_buffer_seconds": 8.0,
    "min_buffer_ms": 5000,
    "max_buffer_ms": 15000,
    "rebuffer_ms": 2500,
    "reason": "memory_pressure"
}"#;

const QUICK_RESUME: &str = r#"{
    "recommended_profile": "fast_start",
    "target_buffer_seconds": 12.0,
    "min_buffer_ms": 3000,
    "max_buffer_ms": 20000,
    "rebuffer_ms": 1200,
    "reason": "default"
}"#;

fn advice(raw: &str) -> BufferAdvice {
    BufferAdvice::from_json(Some(&raw.parse::<serde_json::Value>().unwrap())).unwrap()
}

fn variable_link() -> Scenario {
    Scenario {
        label: "variable throughput",
        bitrate_bps: 6_000_000.0,
        link: vec![
            (6.0, 3_000_000.0),
            (20.0, 1_500_000.0),
            (12.0, 14_000_000.0),
            (25.0, 800_000.0),
            (22.0, 9_000_000.0),
        ],
        actions: vec![],
        watch_secs: 85.0,
    }
}

fn seek_burst() -> Scenario {
    Scenario {
        label: "rapid forward jumps",
        bitrate_bps: 6_000_000.0,
        link: vec![(85.0, 12_000_000.0)],
        actions: vec![
            (10.0, Action::Jump(120.0)),
            (10.5, Action::Jump(240.0)),
            (11.0, Action::Jump(360.0)),
            (11.5, Action::Jump(480.0)),
            (12.0, Action::Jump(600.0)),
        ],
        watch_secs: 85.0,
    }
}

fn rewind() -> Scenario {
    Scenario {
        label: "long rewind",
        bitrate_bps: 6_000_000.0,
        link: vec![(85.0, 12_000_000.0)],
        actions: vec![(60.0, Action::Jump(45.0)), (75.0, Action::Jump(200.0))],
        watch_secs: 85.0,
    }
}

fn short_rewind() -> Scenario {
    Scenario {
        label: "15 s rewind",
        bitrate_bps: 6_000_000.0,
        link: vec![(85.0, 12_000_000.0)],
        actions: vec![(60.0, Action::Jump(45.0))],
        watch_secs: 85.0,
    }
}

fn scenarios() -> Vec<Scenario> {
    vec![variable_link(), seek_burst(), rewind(), short_rewind()]
}

fn describe(policy: &Policy) -> String {
    format!(
        "readahead {}s / cache {}s / max {} B / back {} B / wait {}s",
        policy.readahead_secs,
        policy.cache_secs,
        policy.max_bytes,
        policy.back_bytes,
        policy.pause_wait_secs
    )
}

#[test]
#[ignore = "synthetic model: run with --ignored --nocapture to print the comparison table"]
fn prints_before_after_table() {
    for scenario in scenarios() {
        let bitrate = scenario.bitrate_bps;
        for (label, policy) in [
            ("before (advice ignored)", standard_ignoring_advice()),
            (
                "after (advice applied)",
                advice_applied(&advice(PRESSURE), bitrate),
            ),
            (
                "after (quick resume)",
                advice_applied(&advice(QUICK_RESUME), bitrate),
            ),
            (
                "rejected (profile adopted)",
                advice_adopts_profile(&advice(PRESSURE), bitrate),
            ),
        ] {
            let outcome = run(policy, &scenario);
            println!(
                "{:<20} | {:<25} | start {:>6.0} ms | resume {:>6.0} ms | stalls {:>8.0} ms | dropped {:>10.0} B | abandoned {:>9.0} B | peak {:>10.0} B | played {:>5.1} s",
                scenario.label,
                label,
                outcome.start_ms,
                outcome.resume_avg_ms,
                outcome.stall_ms,
                outcome.wasted_bytes,
                outcome.abandoned_request_bytes,
                outcome.peak_bytes,
                outcome.played_secs
            );
            println!("{:<20}   {}", "", describe(&policy));
        }
    }
}

#[test]
fn advice_never_regresses_start_resume_stalls_or_content_played() {
    for raw in [PRESSURE, QUICK_RESUME] {
        let a = advice(raw);
        for scenario in scenarios() {
            let before = run(standard_ignoring_advice(), &scenario);
            let after = run(advice_applied(&a, scenario.bitrate_bps), &scenario);
            assert!(
                (after.start_ms - before.start_ms).abs() < 1.0,
                "{}: start regressed {} -> {}",
                scenario.label,
                before.start_ms,
                after.start_ms
            );
            assert!(
                after.resume_avg_ms <= before.resume_avg_ms + 1.0,
                "{}: resume regressed {} -> {}",
                scenario.label,
                before.resume_avg_ms,
                after.resume_avg_ms
            );
            assert!(
                after.stall_ms <= before.stall_ms + 1.0,
                "{}: stalls grew {} -> {}",
                scenario.label,
                before.stall_ms,
                after.stall_ms
            );
            assert!(
                after.played_secs >= before.played_secs - 0.001,
                "{}: less content played",
                scenario.label
            );
            assert!(after.peak_bytes <= before.peak_bytes + 1.0);
        }
    }
}

#[test]
fn the_ceiling_binds_only_on_surplus_data() {
    // Under the starved schedule the window never reaches the ceiling, so the
    // advice changes nothing at all; surplus is where the saving shows up.
    let starved = run(
        advice_applied(&advice(PRESSURE), 6_000_000.0),
        &variable_link(),
    );
    let untouched = run(standard_ignoring_advice(), &variable_link());
    assert!((starved.stall_ms - untouched.stall_ms).abs() < 0.01);
    assert!((starved.peak_bytes - untouched.peak_bytes).abs() < 1.0);

    let burst_before = run(standard_ignoring_advice(), &seek_burst());
    let burst_after = run(
        advice_applied(&advice(PRESSURE), 6_000_000.0),
        &seek_burst(),
    );
    assert_eq!(burst_after.peak_bytes, 13_312_500.0);
    assert!(burst_before.peak_bytes > 2.5 * burst_after.peak_bytes);
}

#[test]
fn a_long_rewind_keeps_far_fewer_bytes_on_the_floor() {
    let scenario = rewind();
    let before = run(standard_ignoring_advice(), &scenario);
    let after = run(
        advice_applied(&advice(PRESSURE), scenario.bitrate_bps),
        &scenario,
    );
    // 45 s of prefetched media used to be discarded by the jump to 200 s.
    assert_eq!(before.wasted_bytes, 33_562_500.0);
    assert_eq!(after.wasted_bytes, 11_062_500.0);
    assert!(after.peak_bytes < before.peak_bytes);
    assert_eq!(after.resume_avg_ms, before.resume_avg_ms);
}

#[test]
fn a_short_rewind_stays_served_from_retention() {
    let scenario = short_rewind();
    let before = run(standard_ignoring_advice(), &scenario);
    let after = run(
        advice_applied(&advice(PRESSURE), scenario.bitrate_bps),
        &scenario,
    );
    assert_eq!(before.wasted_bytes, 0.0);
    assert_eq!(after.wasted_bytes, 0.0);
    assert_eq!(after.resume_avg_ms, 0.0);
    // The rejected path shrinks retention to 8 MB (10.7 s) and must refetch.
    let adopted = run(
        advice_adopts_profile(&advice(PRESSURE), scenario.bitrate_bps),
        &scenario,
    );
    assert!(adopted.wasted_bytes > 0.0);
    assert!(adopted.resume_avg_ms > 0.0);
}

#[test]
fn a_faster_resume_threshold_shortens_the_wait_after_a_jump() {
    let scenario = seek_burst();
    let before = run(standard_ignoring_advice(), &scenario);
    let after = run(
        advice_applied(&advice(QUICK_RESUME), scenario.bitrate_bps),
        &scenario,
    );
    assert_eq!(before.resume_avg_ms, 1500.0);
    assert_eq!(after.resume_avg_ms, 1200.0);
}

#[test]
fn adopting_the_recommended_profile_costs_continuity() {
    // Kept as a regression guard for the design decision: honouring
    // `recommended_profile` as a profile replacement buys the smallest memory but
    // pays with stall time on a starved link, and it breaks instant short rewinds.
    let scenario = variable_link();
    let before = run(standard_ignoring_advice(), &scenario);
    let adopted = run(
        advice_adopts_profile(&advice(PRESSURE), scenario.bitrate_bps),
        &scenario,
    );
    assert!(adopted.peak_bytes < before.peak_bytes);
    assert!(adopted.stall_ms > before.stall_ms + 1000.0);
    assert!(adopted.played_secs < before.played_secs);
}

#[test]
fn seek_to_middle_on_constrained_link_stalls_immediately_without_initial_wait() {
    // Synthetic deterministic scenario: seek to 600 s while the link delivers
    // half the stream bitrate (no real media, no network, no player). Because
    // `apply_jump` clears `waiting` with an empty buffer (mirroring
    // `cache-pause-initial=no`), playback resumes on a sub-second sliver and
    // drops straight back into buffering, and the refetch pays the resume
    // threshold of whichever policy is installed.
    const MEMORY_PRESSURE: &str = r#"{
        "recommended_profile": "low_memory",
        "max_buffer_ms": 1500,
        "rebuffer_ms": 500,
        "reason": "memory_pressure"
    }"#;
    let scenario = Scenario {
        label: "seek to middle then 1s play / buffer",
        bitrate_bps: 6_000_000.0,
        // 3 Mbit/s against a 6 Mbit/s stream: the buffer can never catch up.
        link: vec![(30.0, 3_000_000.0)],
        actions: vec![(5.0, Action::Jump(600.0))],
        watch_secs: 30.0,
    };
    let standard = run(standard_ignoring_advice(), &scenario);
    let narrowed = run(
        advice_applied(&advice(MEMORY_PRESSURE), scenario.bitrate_bps),
        &scenario,
    );

    assert!(standard.played_secs >= 600.0);
    assert!(narrowed.played_secs >= 600.0);
    assert!(standard.stall_ms > 0.0);
    assert!(narrowed.stall_ms > 0.0);
    // The jump refetches, so the buffer it had collected is thrown away.
    assert!(standard.wasted_bytes > 0.0);
    // `Standard` waits for its 1.5 s `cache-pause-wait`; the advice may only
    // shorten it, to `rebuffer_ms` clamped onto `MIN_PAUSE_WAIT_SECS`.
    assert_eq!(standard.resume_avg_ms, 1500.0);
    assert_eq!(narrowed.resume_avg_ms, 500.0);
}
