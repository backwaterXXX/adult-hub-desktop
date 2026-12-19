//! `/api/v1/version` contract tests: a numeric capability must not cost us the
//! rest of the response, and an unknown value is never a confirmation.

use super::*;

fn version(json: &str) -> ApiVersionResponse {
    serde_json::from_str(json).expect("version response parses")
}

#[test]
fn an_integer_capability_does_not_break_the_whole_response() {
    // Backend 0.8.6 reports a numeric level next to the boolean capabilities.
    // With a `HashMap<String, bool>` this entire response failed to parse, which
    // silently dropped every other capability.
    let response = version(
        r#"{
            "api_version": "v1",
            "supported_versions": ["v1"],
            "server_version": "0.8.6",
            "status": "ok",
            "capabilities": {
                "video_phash": true,
                "playback_quality_metrics_version": 2,
                "desktop_api": true
            },
            "endpoints": {"video_phash": "/api/v1/video-phash"}
        }"#,
    );

    assert!(response.has_capability("video_phash"));
    assert!(response.has_capability("desktop_api"));
    assert_eq!(response.playback_quality_metrics_version(), Some(2));
    assert!(response.offers_video_phash());
    assert_eq!(
        response.endpoints.get("video_phash").map(String::as_str),
        Some("/api/v1/video-phash")
    );
}

#[test]
fn a_server_without_capabilities_keeps_the_older_contract() {
    // 0.8.5 and older: no `capabilities`, no `endpoints`. Nothing may be assumed.
    let response = version(
        r#"{
            "api_version": "v1",
            "supported_versions": ["v1"],
            "server_version": "0.8.5",
            "status": "ok"
        }"#,
    );

    assert_eq!(response.playback_quality_metrics_version(), None);
    assert!(!response.offers_video_phash());
    assert!(!response.has_capability("video_phash"));
    assert!(response.capabilities.is_empty());
}

#[test]
fn an_unknown_or_mistyped_level_is_not_a_confirmation() {
    for json in [
        // A boolean is not a level.
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{"playback_quality_metrics_version":true}}"#,
        // Free text the client does not understand.
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{"playback_quality_metrics_version":"v2-future"}}"#,
        // Level zero is not a contract.
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{"playback_quality_metrics_version":0}}"#,
        // A negative level is nonsense, not "at least v2".
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{"playback_quality_metrics_version":-2}}"#,
        // Missing key, empty capabilities.
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{}}"#,
    ] {
        let response = version(json);
        assert_eq!(response.playback_quality_metrics_version(), None, "{json}");
    }
}

#[test]
fn a_numeric_level_in_text_form_is_accepted() {
    let response = version(
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{"playback_quality_metrics_version":"2"}}"#,
    );
    assert_eq!(response.playback_quality_metrics_version(), Some(2));
}

#[test]
fn a_numeric_capability_counts_as_a_flag_only_when_positive() {
    let enabled = version(
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{"video_phash":1}}"#,
    );
    assert!(enabled.has_capability("video_phash"));

    let disabled = version(
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "capabilities":{"video_phash":0}}"#,
    );
    assert!(!disabled.has_capability("video_phash"));
}

#[test]
fn the_published_endpoint_alone_announces_the_phash_api() {
    let response = version(
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "endpoints":{"video_phash":"/api/v1/video-phash"}}"#,
    );
    assert!(response.offers_video_phash());

    let blank = version(
        r#"{"api_version":"v1","supported_versions":["v1"],"server_version":"0.8.6","status":"ok",
            "endpoints":{"video_phash":"  "}}"#,
    );
    assert!(!blank.offers_video_phash());
}
