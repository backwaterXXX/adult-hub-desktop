//! Playback-quality payload tests: only measurements travel, never zeroes in
//! place of a missing sample.

use super::quality::playback_quality_user_agent;
use super::test_support::*;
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

#[test]
fn quality_report_serializes_stage4_diagnostics_only_when_present() {
    let mut report = PlaybackQualityReport::new("session-stage4");
    report.started = true;
    report.client_platform = Some("desktop".to_string());
    report.buffer_profile = Some("standard".to_string());
    report.bitrate_bps = Some(4_500_000);
    report.error_category = Some("network".to_string());
    report.playback_duration_ms = Some(120_000);

    let json = payload(&report);
    assert_eq!(json["client_platform"], "desktop");
    assert_eq!(json["buffer_profile"], "standard");
    assert_eq!(json["bitrate_bps"], 4_500_000);
    assert_eq!(json["error_category"], "network");
    assert_eq!(json["playback_duration_ms"], 120_000);
    assert!(json.get("video_id").is_none());
}

/// The released desktop client shipped no application version anywhere the
/// measurement reads, so every desktop cohort collapsed to `client_version =
/// unknown` (backend `client_version_of` treats the transport's default
/// `reqwest/<version>` agent as an engine token, never a version). This test
/// pins the fix at the wire: the quality-report request alone carries a
/// canonical User-Agent naming this build, so the backend can attribute it.
#[test]
fn quality_report_request_carries_the_desktop_version_user_agent() {
    let expected_agent = playback_quality_user_agent();
    let (server_url, handle) = spawn_mock_server(move |line, headers, body| {
        assert!(
            line.starts_with("POST /api/v1/usage/playback-quality "),
            "unexpected request line: {line}"
        );
        let wire_agent = headers
            .lines()
            .map(str::trim_end)
            .find(|l| l.to_ascii_lowercase().starts_with("user-agent:"))
            .and_then(|l| l.split_once(':'))
            .map(|(_, value)| value.trim())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            wire_agent, expected_agent,
            "the quality report must advertise exactly the canonical app agent, saw: {wire_agent:?}"
        );
        assert!(
            wire_agent
                .to_ascii_lowercase()
                .starts_with("adulthub-desktop/"),
            "agent is not in the backend's app-version token form: {wire_agent}"
        );
        assert!(
            body.contains("\"session_id\""),
            "the payload still carries the session id: {body}"
        );
        assert!(
            !body.to_ascii_lowercase().contains("user-agent"),
            "the version belongs in the header, not the body: {body}"
        );
        (
            200,
            vec![("Content-Type", "application/json")],
            r#"{"status":"ok"}"#.to_string(),
        )
    });

    let client = AdultHubClient::new(&server_url).expect("init client");
    let mut report = PlaybackQualityReport::new("session-ua");
    report.started = true;
    report.rebuffer_count = 1;
    client
        .post_playback_quality(&report)
        .expect("report accepted");
    handle.join().unwrap();
}

/// Regression on the exact failure mode that made TV's version unreadable: the
/// backend recognises only the dash/underscore tokens in `APP_VERSION_TOKENS`
/// (`adulthub-desktop`, `adult-hub-desktop`), so a name with spaces ("Adult Hub
/// Desktop") or an engine agent (reqwest/mpv) yields `unknown`. This agent must
/// be the token form, a single word, name-slash-version.
#[test]
fn quality_user_agent_names_the_app_not_the_engine() {
    let agent = playback_quality_user_agent();
    let lower = agent.to_ascii_lowercase();
    assert!(
        lower.starts_with("adulthub-desktop/") || lower.starts_with("adult-hub-desktop/"),
        "backend client_version_of would not match this agent: {agent}"
    );
    assert!(
        !lower.contains("adult hub desktop"),
        "spaces are not a token: {agent}"
    );
    for engine in ["reqwest", "mpv", "tauri", "okhttp"] {
        assert!(
            !lower.contains(engine),
            "an engine token makes the version unreadable: {agent}"
        );
    }
    // The version is the crate's own build version, never a hand-written literal.
    assert_eq!(
        agent.split_once('/').map(|(_, v)| v),
        Some(env!("CARGO_PKG_VERSION")),
        "agent must report the real build version"
    );
}
