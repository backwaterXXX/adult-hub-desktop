//! Minimal playback-quality report built from what the player really measures.
//!
//! This is sent once per playback session and never on a UI refresh: a report
//! that says nothing new is worse than no report. Nothing identifying the
//! content travels with it — no title, no URL, no token — only counters and the
//! client-generated session id.

use adult_hub_client::PlaybackQualityReport;
use adult_hub_player::PlaybackStats;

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
}

impl QualitySample {
    /// Reads the session out of the player's counters.
    ///
    /// A counter the player does not track stays `None`: "no sample" must never
    /// look like "zero".
    pub(crate) fn from_stats(stats: &PlaybackStats) -> Self {
        Self {
            started: stats.width.is_some_and(|width| width > 0),
            // The player reports no first-frame timestamp of its own.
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
        }
    }

    pub(crate) fn into_report(self, session_id: &str) -> PlaybackQualityReport {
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
            metrics_version: adult_hub_client::PLAYBACK_QUALITY_METRICS_VERSION,
        }
    }
}

/// Session id for one playback: generated here, so it carries neither the
/// account nor the video.
pub(crate) fn new_quality_session_id() -> String {
    format!("desktop-{}", uuid::Uuid::new_v4())
}

/// Reports the quality of the session that is ending, at most once: `reported`
/// is the per-session guard, set when the report leaves. Returns whether a
/// report was queued.
///
/// Called from the end of a playback (EOF, stop, navigation, sign-out), never
/// from a polling tick, so no periodic telemetry is produced.
pub(crate) fn report_session_quality(
    reporter: &PlaybackReporter,
    stats: &PlaybackStats,
    reported: &std::sync::atomic::AtomicBool,
) -> bool {
    use std::sync::atomic::Ordering;
    let sample = QualitySample::from_stats(stats);
    if !sample.started
        && sample.rebuffer_count == 0
        && sample.dropped_frames.is_none()
        && sample.seek_resume_count == 0
    {
        // Nothing was measured at all: no request.
        return false;
    }
    if reported.swap(true, Ordering::SeqCst) {
        return false;
    }
    reporter.report_playback_quality(sample.into_report(&new_quality_session_id()));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> PlaybackStats {
        PlaybackStats::default()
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
        assert_eq!(report.metrics_version, 1);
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
        assert!(id.starts_with("desktop-"));
        assert_eq!(id.len(), "desktop-".len() + 36);
        assert!(!id.contains("telegram"));
    }
}
