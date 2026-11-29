//! One check per probed source, folded into the state the UI shows.

use super::redact::redact_diagnostics;

/// Connection diagnostics shown in Settings → Integrations. Every probe
/// reports one of these states plus a short explanation, so the UI can never
/// imply success for a check that was skipped, timed out or never ran.
pub(super) const CHECK_NOT_CHECKED: &str = "not-checked";
pub(super) const CHECK_CHECKING: &str = "checking";
pub(super) const CHECK_CONNECTED: &str = "connected";
pub(super) const CHECK_PARTIAL: &str = "partial";
pub(super) const CHECK_ERROR: &str = "error";
pub(super) const CHECK_SKIPPED: &str = "not-configured";

pub(super) struct Check {
    pub(super) state: &'static str,
    pub(super) detail: String,
}

impl Check {
    pub(super) fn connected(detail: impl Into<String>) -> Self {
        Self {
            state: CHECK_CONNECTED,
            detail: detail.into(),
        }
    }

    pub(super) fn error(detail: impl Into<String>) -> Self {
        Self {
            state: CHECK_ERROR,
            detail: redact_diagnostics(&detail.into()),
        }
    }

    pub(super) fn skipped(detail: impl Into<String>) -> Self {
        Self {
            state: CHECK_SKIPPED,
            detail: detail.into(),
        }
    }
}

/// Fold per-source checks into one surfaced state: an error dominates, a mix of
/// working and failing sources is partial, and nothing but skipped sources can
/// never report success.
pub(super) fn merge_checks(parts: Vec<Check>) -> Check {
    let detail = parts
        .iter()
        .map(|part| part.detail.as_str())
        .filter(|detail| !detail.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let states = parts
        .iter()
        .map(|part| part.state)
        .collect::<Vec<&'static str>>();
    let any = |want: &str| states.contains(&want);
    let state = if states.is_empty() || any(CHECK_NOT_CHECKED) {
        CHECK_NOT_CHECKED
    } else if any(CHECK_SKIPPED) && states.iter().all(|state| *state == CHECK_SKIPPED) {
        CHECK_SKIPPED
    } else if any(CHECK_ERROR) && any(CHECK_CONNECTED) {
        CHECK_PARTIAL
    } else if any(CHECK_ERROR) {
        CHECK_ERROR
    } else if any(CHECK_PARTIAL) {
        CHECK_PARTIAL
    } else if any(CHECK_CONNECTED) {
        CHECK_CONNECTED
    } else {
        CHECK_NOT_CHECKED
    };
    Check { state, detail }
}

/// The text under the connection card once every probe has reported.
pub(super) fn overall_status(failed: bool, partial: bool) -> &'static str {
    if failed {
        "Connection check finished with failures"
    } else if partial {
        "Connection check finished: some sources incomplete"
    } else {
        "Connection check passed"
    }
}

/// A red artwork badge is only honest for a probed failure, never for a skip.
pub(super) fn thumbnail_check_failed(state: &str) -> bool {
    matches!(state, CHECK_ERROR | CHECK_PARTIAL)
}

/// The check produced when a probe did not answer within its budget.
pub(super) fn timed_out_check(label: &str, elapsed: &str) -> Check {
    Check::error(format!("{label}: timed out ({elapsed})"))
}

/// The check produced when a probe answered with an error.
pub(super) fn probe_error_check(label: &str, error: &str) -> Check {
    Check::error(format!("{label}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_checks_never_report_success_for_skipped_work() {
        let only_skips = merge_checks(vec![
            Check::skipped("Video service: not configured"),
            Check::skipped("Stream probe skipped: no session"),
        ]);
        assert_eq!(only_skips.state, CHECK_SKIPPED);

        let mixed = merge_checks(vec![
            Check::connected("Adult Hub image sample: loaded 5/5 posters"),
            Check::error("Resolver image sample: download failed"),
        ]);
        assert_eq!(mixed.state, CHECK_PARTIAL);
        assert!(mixed.detail.contains("loaded 5/5"));

        let all_fail = merge_checks(vec![
            Check::error("unreachable"),
            Check::skipped("not configured"),
        ]);
        assert_eq!(all_fail.state, CHECK_ERROR);

        let nothing_ran = merge_checks(Vec::new());
        assert_eq!(nothing_ran.state, CHECK_NOT_CHECKED);
    }

    #[test]
    fn timeouts_and_probe_errors_keep_the_source_label() {
        let timed_out = timed_out_check("Video service", "20s");
        assert_eq!(timed_out.state, CHECK_ERROR);
        assert_eq!(timed_out.detail, "Video service: timed out (20s)");

        let failed = probe_error_check("Stream access", "connection refused");
        assert_eq!(failed.state, CHECK_ERROR);
        assert_eq!(failed.detail, "Stream access: connection refused");
    }

    #[test]
    fn overall_status_names_failures_and_partial_results() {
        assert_eq!(
            overall_status(true, false),
            "Connection check finished with failures"
        );
        // A failure dominates the partial wording even when both are set.
        assert_eq!(
            overall_status(true, true),
            "Connection check finished with failures"
        );
        assert_eq!(
            overall_status(false, true),
            "Connection check finished: some sources incomplete"
        );
        assert_eq!(overall_status(false, false), "Connection check passed");
    }

    #[test]
    fn the_artwork_badge_is_only_red_for_probed_failures() {
        assert!(thumbnail_check_failed(CHECK_ERROR));
        assert!(thumbnail_check_failed(CHECK_PARTIAL));
        assert!(!thumbnail_check_failed(CHECK_CONNECTED));
        assert!(!thumbnail_check_failed(CHECK_SKIPPED));
        assert!(!thumbnail_check_failed(CHECK_CHECKING));
        assert!(!thumbnail_check_failed(CHECK_NOT_CHECKED));
    }
}
