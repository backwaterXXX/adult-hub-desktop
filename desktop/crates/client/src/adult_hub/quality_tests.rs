//! Playback-quality payload tests: only measurements travel, never zeroes in
//! place of a missing sample.

use super::*;

fn payload(report: &PlaybackQualityReport) -> serde_json::Value {
    serde_json::to_value(report).expect("quality report serializes")
}

#[test]
fn quality_report_omits_metrics_that_were_never_measured() {
    let mut report = PlaybackQualityReport::new("session-1");
    report.started = true;
    report.rebuffer_count = 2;
    report.rebuffer_duration_ms = 1500;

    let json = payload(&report);
    assert_eq!(json["session_id"], "session-1");
    assert_eq!(json["started"], true);
    assert_eq!(json["rebuffer_count"], 2);
    assert_eq!(json["rebuffer_duration_ms"], 1500);
    assert_eq!(json["metrics_version"], 1);
    for absent in [
        "first_frame_ms",
        "seek_resume_avg_ms",
        "dropped_frames",
        "seek_instant_count",
        "retry_count",
    ] {
        assert!(
            json.get(absent).is_none() || json[absent].is_null(),
            "{absent} must not be reported when unmeasured: {json}"
        );
    }
}

#[test]
fn quality_report_keeps_real_zero_measurements_and_measured_options() {
    let mut report = PlaybackQualityReport::new("session-2");
    report.started = true;
    report.first_frame_ms = Some(0);
    report.seek_resume_count = 0;
    report.seek_resume_avg_ms = Some(420);
    report.dropped_frames = Some(0);

    let json = payload(&report);
    // A measured zero is a measurement: it stays in the payload.
    assert_eq!(json["first_frame_ms"], 0);
    assert_eq!(json["dropped_frames"], 0);
    assert_eq!(json["seek_resume_avg_ms"], 420);
    assert_eq!(json["seek_resume_count"], 0);
    assert!(
        json.get("seek_instant_count").is_none(),
        "an unmeasured count is omitted, not sent as zero"
    );
}

#[test]
fn quality_report_without_any_measurement_is_not_worth_sending() {
    let report = PlaybackQualityReport::new("session-3");
    assert!(!report.has_measurement());

    let mut started_only = PlaybackQualityReport::new("session-4");
    started_only.started = true;
    assert!(started_only.has_measurement());

    let mut measured = PlaybackQualityReport::new("session-5");
    measured.first_frame_ms = Some(820);
    assert!(measured.has_measurement());
}
