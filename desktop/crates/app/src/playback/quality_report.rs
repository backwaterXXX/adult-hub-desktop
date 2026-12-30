//! Minimal playback-quality report built from what the player really measures.
//!
//! This is sent once per playback session and never on a UI refresh: a report
//! that says nothing new is worse than no report. Nothing identifying the
//! content travels with it — no title, no URL, no token — only counters and the
//! client-generated session id.

use adult_hub_client::PlaybackQualityReport;
use adult_hub_player::PlaybackStats;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use crate::playback::WatchTimeline;
use crate::playback::descriptor::current_playback_session;
use crate::reporter::PlaybackReporter;

/// Measurements of one playback session, before they become a payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct QualitySample {
    pub started: bool,
    pub first_frame_ms: Option<u64>,
    pub rebuffer_count: u32,
    pub rebuffer_duration_ms: u64,
    pub seek_resume_count: u32,
    pub seek_resume_avg_ms: Option<u64>,
    pub seek_instant_count: Option<u32>,
    pub dropped_frames: Option<u64>,
    pub retry_count: Option<u32>,
    pub client_platform: Option<String>,
    pub playback_duration_ms: Option<u64>,
    pub error_category: Option<String>,
    pub buffer_profile: Option<String>,
    pub bitrate_bps: Option<u64>,
}

impl QualitySample {
    /// Whether every counter a v2 report must carry was really measured.
    ///
    /// `rebuffer_count`, `rebuffer_duration_ms` and `seek_resume_count` are
    /// always sampled from the player; the three optional ones are not, and a
    /// missing sample must never be sent as a zero.
    pub(crate) fn complete_for_v2(&self) -> bool {
        self.seek_instant_count.is_some()
            && self.retry_count.is_some()
            && self.dropped_frames.is_some()
    }

    /// Reads the session out of the player's counters.
    ///
    /// A counter the player does not track stays `None`: "no sample" must never
    /// look like "zero".
    pub(crate) fn from_stats(stats: &PlaybackStats) -> Self {
        let total_bitrate = [stats.video_bitrate, stats.audio_bitrate]
            .into_iter()
            .flatten()
            .filter(|value| value.is_finite() && *value > 0.0)
            .sum::<f64>();
        let bitrate_bps = if total_bitrate > 0.0 {
            Some((total_bitrate.round() as u64).min(500_000_000))
        } else {
            None
        };
        Self {
            started: stats.width.is_some_and(|width| width > 0),
            // The player has no clock for either: they come from the session's
            // [`WatchTimeline`], which [`Self::apply_watch`] merges in.
            first_frame_ms: None,
            rebuffer_count: stats.stall_count,
            rebuffer_duration_ms: (stats.total_stalled_duration_secs.max(0.0) * 1000.0).round()
                as u64,
            seek_resume_count: stats.seek_resume_count,
            seek_resume_avg_ms: stats
                .seek_resume_avg_ms
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| value.round() as u64),
            // Not measured: the player tracks stalls around a seek, not which
            // seeks resumed instantly.
            seek_instant_count: None,
            dropped_frames: stats.dropped_frames,
            retry_count: None,
            client_platform: Some("desktop".to_string()),
            // Filled from the session timeline, like the start latency.
            playback_duration_ms: None,
            error_category: None,
            buffer_profile: stats
                .buffer_profile_name
                .as_deref()
                .map(|name| name.trim().chars().take(32).collect::<String>())
                .filter(|name| !name.is_empty()),
            bitrate_bps,
        }
    }

    /// Merges the two session-length numbers the player cannot measure.
    ///
    /// A timeline that never saw a tick keeps saying nothing: an unmeasured
    /// duration is left out of the payload instead of arriving as a zero, which
    /// the backend would read as "watched for no time at all".
    pub(crate) fn apply_watch(&mut self, timeline: &WatchTimeline) {
        self.first_frame_ms = timeline.first_frame_ms();
        self.playback_duration_ms = timeline.watched_duration_ms();
    }

    /// The payload the client sends by default: the version it ships.
    ///
    /// Production always goes through [`Self::into_report_with_version`] with
    /// the gate's answer, so only the tests build a report this way.
    #[cfg(test)]
    pub(crate) fn into_report(self, session_id: &str) -> PlaybackQualityReport {
        self.into_report_with_version(
            session_id,
            adult_hub_client::PLAYBACK_QUALITY_METRICS_VERSION,
        )
    }

    /// Builds the payload for an explicit metrics version; `2` is only reached
    /// through [`crate::quality_metrics::metrics_version_for_report`].
    pub(crate) fn into_report_with_version(
        self,
        session_id: &str,
        metrics_version: u32,
    ) -> PlaybackQualityReport {
        PlaybackQualityReport {
            session_id: session_id.to_string(),
            started: self.started,
            first_frame_ms: self.first_frame_ms,
            rebuffer_count: self.rebuffer_count,
            rebuffer_duration_ms: self.rebuffer_duration_ms,
            seek_resume_count: self.seek_resume_count,
            seek_resume_avg_ms: self.seek_resume_avg_ms,
            seek_instant_count: self.seek_instant_count,
            dropped_frames: self.dropped_frames,
            retry_count: self.retry_count,
            metrics_version,
            client_platform: self.client_platform,
            playback_duration_ms: self.playback_duration_ms,
            error_category: self.error_category,
            buffer_profile: self.buffer_profile,
            bitrate_bps: self.bitrate_bps,
        }
    }
}

/// What one playback session is allowed to report.
///
/// `reported` is the per-session guard; `server_metrics_version` is what the
/// connected server announced for *this* account (`None`: nothing announced, or
/// the cache belongs to another session); `watch` is the timeline of the movie
/// that is playing now.
#[derive(Clone)]
pub(crate) struct PlaybackQualitySink {
    reported: Arc<AtomicBool>,
    server_metrics_version: Option<u32>,
    watch: Arc<Mutex<WatchTimeline>>,
}

impl PlaybackQualitySink {
    pub(crate) fn new(
        reported: Arc<AtomicBool>,
        server_metrics_version: Option<u32>,
        watch: Arc<Mutex<WatchTimeline>>,
    ) -> Self {
        Self {
            reported,
            server_metrics_version,
            watch,
        }
    }

    /// Metrics version this session may use, given what it measured.
    pub(crate) fn metrics_version(&self, sample: &QualitySample) -> u32 {
        crate::quality_metrics::metrics_version_for_report(
            self.server_metrics_version,
            sample.complete_for_v2(),
        )
    }

    /// Takes the once-per-session right to report; `false` when another caller
    /// already took it.
    ///
    /// The flag is shared by every clone of the sink, so two ends of one playback
    /// (EOF and sign-out, say) cannot produce two reports for one session.
    pub(crate) fn claim_report(&self) -> bool {
        use std::sync::atomic::Ordering;
        !self.reported.swap(true, Ordering::SeqCst)
    }
}

/// Session id for one playback: generated here, so it carries neither the
/// account nor the video.
///
/// Must stay a bare UUID: the backend accepts `session_id` only as
/// `[A-Fa-f0-9-]{16,64}`, so any alphabetic prefix made every report here a
/// rejected 400 that the caller logged at `debug` and dropped.
pub(crate) fn new_quality_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The `session_id` a quality report goes out under.
///
/// Every range of the opening that is ending was booked under the id the start put in
/// `X-Playback-Session-Id`, and a bare UUID is legal in both shapes the backend accepts
/// (`[A-Za-z0-9_-]{8,64}` on the stream route, `[A-Fa-f0-9-]{16,64}` here), so the report and
/// the usage rows it explains name one session instead of two. An opening that streamed no
/// session - a file played by hand, a stream that never got a name - generates a fresh id
/// rather than borrowing the previous film's.
pub(crate) fn report_session_id(stream_session: Option<&str>) -> String {
    stream_session
        .filter(|id| super::descriptor::session_id_is_usable(id))
        .map(str::to_string)
        .unwrap_or_else(new_quality_session_id)
}

/// Reports the quality of the session that is ending, at most once: the sink's
/// guard is set when the report leaves. Returns whether a report was queued.
///
/// Called from the end of a playback (EOF, stop, navigation, sign-out), never
/// from a polling tick, so no periodic telemetry is produced.
pub(crate) fn report_session_quality(
    reporter: &PlaybackReporter,
    stats: &PlaybackStats,
    sink: &PlaybackQualitySink,
) -> bool {
    let mut sample = QualitySample::from_stats(stats);
    let watched = sink
        .watch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sample.apply_watch(&watched);
    drop(watched);
    if !sample.started
        && sample.rebuffer_count == 0
        && sample.dropped_frames.is_none()
        && sample.seek_resume_count == 0
        && sample.playback_duration_ms.unwrap_or(0) == 0
    {
        // Nothing was measured at all: no request.
        return false;
    }
    let metrics_version = sink.metrics_version(&sample);
    if !sink.claim_report() {
        return false;
    }
    reporter.report_playback_quality(sample.into_report_with_version(
        &report_session_id(current_playback_session().as_deref()),
        metrics_version,
    ));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::WatchInput;
    use crate::playback::descriptor;
    use std::time::{Duration, Instant};

    fn stats() -> PlaybackStats {
        PlaybackStats::default()
    }

    /// The report and the ranges it describes have to name one session, and a name the report
    /// body would reject must never turn a bound report into a 400.
    #[test]
    fn a_report_names_the_session_its_stream_opened_under() {
        let opened = new_quality_session_id();
        assert_eq!(report_session_id(Some(&opened)), opened);
        let invented = report_session_id(None);
        assert_eq!(invented.len(), 36, "a report is never left without an id");
        assert_ne!(invented, report_session_id(None));
        // An id the report body would reject is replaced rather than sent: a 400 loses the
        // measurement as surely as a missing header, and the ranges stay under the old name.
        let too_long = "z".repeat(65);
        for rejected in ["short", "nottex-00000000000000", too_long.as_str()] {
            let id = report_session_id(Some(rejected));
            assert_ne!(id, rejected);
            assert!(descriptor::session_id_is_usable(&id));
        }
    }

    #[test]
    fn a_measured_session_maps_every_collected_counter() {
        let mut stats = stats();
        stats.width = Some(1920);
        stats.height = Some(1080);
        stats.stall_count = 3;
        stats.total_stalled_duration_secs = 4.5;
        stats.seek_resume_count = 2;
        stats.seek_resume_avg_ms = Some(310.6);
        stats.dropped_frames = Some(0);

        let report = QualitySample::from_stats(&stats).into_report("session-1");

        assert!(report.started);
        assert_eq!(report.rebuffer_count, 3);
        assert_eq!(report.rebuffer_duration_ms, 4500);
        assert_eq!(report.seek_resume_count, 2);
        assert_eq!(report.seek_resume_avg_ms, Some(311));
        assert_eq!(
            report.dropped_frames,
            Some(0),
            "a measured zero is a measurement"
        );
        assert_eq!(report.client_platform.as_deref(), Some("desktop"));
        assert_eq!(report.metrics_version, 1);
    }

    #[test]
    fn stage4_desktop_sample_carries_buffer_profile_and_bitrate_only_when_measured() {
        let mut stats = stats();
        stats.width = Some(1920);
        stats.buffer_profile_name = Some("Large (4K)".to_string());
        stats.video_bitrate = Some(3_500_000.0);
        stats.audio_bitrate = Some(192_000.0);

        let report = QualitySample::from_stats(&stats).into_report("session-s4");
        assert_eq!(report.client_platform.as_deref(), Some("desktop"));
        assert_eq!(report.buffer_profile.as_deref(), Some("Large (4K)"));
        assert_eq!(report.bitrate_bps, Some(3_692_000));
        assert_eq!(report.playback_duration_ms, None);
        assert_eq!(report.error_category, None);
    }

    #[test]
    fn counters_the_player_does_not_track_stay_absent() {
        let report = QualitySample::from_stats(&stats()).into_report("session-2");
        assert_eq!(report.first_frame_ms, None);
        assert_eq!(report.seek_instant_count, None);
        assert_eq!(report.retry_count, None);
        assert_eq!(report.seek_resume_avg_ms, None);
        assert!(!report.has_measurement(), "an empty sample says nothing");
    }

    #[test]
    fn the_payload_json_omits_absent_counters() {
        let mut stats = stats();
        stats.width = Some(1280);
        let report = QualitySample::from_stats(&stats).into_report("session-3");
        let json = serde_json::to_value(&report).expect("serializes");

        assert_eq!(json["session_id"], "session-3");
        for absent in [
            "first_frame_ms",
            "seek_instant_count",
            "retry_count",
            "dropped_frames",
        ] {
            assert!(json.get(absent).is_none(), "{absent} in {json}");
        }
    }

    #[test]
    fn a_session_id_never_carries_a_title_or_a_token() {
        let id = new_quality_session_id();
        assert_eq!(id.len(), 36);
        assert!(!id.contains("desktop"));
        assert!(!id.contains("telegram"));
    }

    /// A prefix here was invisible breakage: the backend accepts `session_id`
    /// only as `[A-Fa-f0-9-]{16,64}` and drops the rest at `debug` level.
    #[test]
    fn a_session_id_survives_the_backend_character_set() {
        for _ in 0..256 {
            let id = new_quality_session_id();
            assert_eq!(id.len(), 36, "{id} is outside 16..=64");
            assert!(
                id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'),
                "{id} would be rejected by the backend"
            );
        }
    }

    /// The two fields that were NULL in every desktop session are the two the
    /// session timeline fills, and they survive the trip into the payload.
    #[test]
    fn the_session_timeline_supplies_start_latency_and_watch_time() {
        let base = Instant::now();
        let mut timeline = WatchTimeline::default();
        timeline.begin_session(base);
        for index in 1..=20 {
            let input = WatchInput {
                media_loaded: true,
                presented: index >= 4,
                ..Default::default()
            };
            timeline.observe(base + Duration::from_millis(index * 100), input, Some(base));
        }

        let mut stats = stats();
        stats.width = Some(1_280);
        let mut sample = QualitySample::from_stats(&stats);
        assert_eq!(
            sample.first_frame_ms, None,
            "the player itself still has no clock for it"
        );

        sample.apply_watch(&timeline);
        assert_eq!(sample.first_frame_ms, Some(400));
        assert_eq!(sample.playback_duration_ms, Some(1_600));

        let report = sample.into_report("session-watch");
        assert_eq!(report.first_frame_ms, Some(400));
        assert_eq!(report.playback_duration_ms, Some(1_600));
    }

    #[test]
    fn a_timeline_that_saw_nothing_adds_nothing() {
        let mut sample = QualitySample::from_stats(&stats());
        sample.apply_watch(&WatchTimeline::default());
        assert_eq!(sample.first_frame_ms, None);
        assert_eq!(
            sample.playback_duration_ms, None,
            "an unobserved session is absent, not a zero-length one"
        );
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    fn measured_stats() -> PlaybackStats {
        PlaybackStats {
            width: Some(1920),
            stall_count: 1,
            total_stalled_duration_secs: 0.5,
            seek_resume_count: 1,
            seek_resume_avg_ms: Some(250.0),
            dropped_frames: Some(0),
            ..Default::default()
        }
    }

    fn sink(server_metrics_version: Option<u32>) -> PlaybackQualitySink {
        PlaybackQualitySink::new(
            Arc::new(AtomicBool::new(false)),
            server_metrics_version,
            new_watch(),
        )
    }

    fn new_watch() -> Arc<Mutex<WatchTimeline>> {
        Arc::new(Mutex::new(WatchTimeline::default()))
    }

    #[test]
    fn the_player_cannot_fill_every_v2_counter_yet() {
        let sample = QualitySample::from_stats(&measured_stats());
        assert!(
            !sample.complete_for_v2(),
            "instant seeks and retries are not measured, so v2 is not claimable"
        );
        assert_eq!(sample.seek_instant_count, None);
        assert_eq!(sample.retry_count, None);
    }

    #[test]
    fn a_confirmed_server_still_gets_v1_while_a_counter_is_unmeasured() {
        let sample = QualitySample::from_stats(&measured_stats());
        // The server announced v2, but the sample is incomplete: the report must
        // not claim v2 and must not invent zeros for the missing counters.
        assert_eq!(sink(Some(2)).metrics_version(&sample), 1);

        let report = sample.into_report("session-1");
        assert_eq!(report.metrics_version, 1);
        assert_eq!(report.seek_instant_count, None);
        assert_eq!(report.retry_count, None);
    }

    #[test]
    fn v2_is_used_only_when_server_and_sample_agree() {
        let complete = QualitySample {
            started: true,
            first_frame_ms: Some(420),
            rebuffer_count: 0,
            rebuffer_duration_ms: 0,
            seek_resume_count: 0,
            seek_resume_avg_ms: None,
            seek_instant_count: Some(2),
            dropped_frames: Some(0),
            retry_count: Some(1),
            ..Default::default()
        };
        assert!(complete.clone().complete_for_v2());
        assert_eq!(sink(Some(2)).metrics_version(&complete), 2);
        assert_eq!(
            sink(None).metrics_version(&complete),
            1,
            "a server that announced nothing never gets v2"
        );
        assert_eq!(
            sink(Some(1)).metrics_version(&complete),
            1,
            "a v1-only server never gets v2"
        );

        let report = complete.into_report_with_version("session-2", 2);
        assert_eq!(report.metrics_version, 2);
        assert_eq!(report.seek_instant_count, Some(2));
        assert_eq!(report.retry_count, Some(1));
    }

    #[test]
    fn the_once_per_session_guard_lets_only_the_first_caller_through() {
        let reported = Arc::new(AtomicBool::new(false));
        let watch = new_watch();
        let first = PlaybackQualitySink::new(reported.clone(), Some(2), watch.clone());
        let second = PlaybackQualitySink::new(reported, Some(2), watch);
        let sample = QualitySample::from_stats(&measured_stats());

        // The gate itself does not consume the right to report; sending does.
        assert_eq!(first.metrics_version(&sample), 1);
        assert_eq!(second.metrics_version(&sample), 1);

        assert!(first.claim_report(), "the first end of the session reports");
        assert!(
            !second.claim_report(),
            "the second end must not report the same session again"
        );
        assert!(!first.claim_report(), "and neither may the first, twice");
    }

    #[test]
    fn two_sessions_do_not_share_the_guard() {
        let playback_a = sink(Some(2));
        let playback_b = sink(Some(2));

        assert!(playback_a.claim_report());
        assert!(
            playback_b.claim_report(),
            "a new sink is a new playback session"
        );
    }
}
