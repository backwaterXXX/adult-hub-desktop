//! Retrying the first page after a failure.

use super::super::*;

/// Retries a failed first page through the normal category switch, so query,
/// filters, cache key and request generation behave like a fresh tab open.
pub(super) fn install_page_retry_handler(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.on_retry_catalog_page(move || {
        let Some(ui) = weak.upgrade() else { return };
        let gate = page_retry_gate(
            ui.get_catalog_page_error().as_str(),
            true,
            ui.get_is_loading_catalog(),
        );
        if gate != PageRetryGate::Proceed {
            return;
        }
        ui.invoke_filter_category(ui.get_active_category());
    });
}

/// Outcome of a "retry the current catalog page" request before any work runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageRetryGate {
    /// No first-page error is showing, or this was not an explicit Retry click.
    NoRetry,
    /// A page request is already in flight.
    InFlight,
    /// The current category may be refetched.
    Proceed,
}

/// Only the banner's Retry refetches a failed page, and never while another
/// page request is running: scroll-driven or automatic callers cannot retry.
pub(crate) fn page_retry_gate(error: &str, force_retry: bool, loading: bool) -> PageRetryGate {
    if error.trim().is_empty() || !force_retry {
        return PageRetryGate::NoRetry;
    }
    if loading {
        return PageRetryGate::InFlight;
    }
    PageRetryGate::Proceed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_retry_gate_requires_an_explicit_retry_click() {
        // Scroll-driven or automatic callers never retry a failed page by
        // themselves, even with the banner visible.
        assert_eq!(
            page_retry_gate("api error (HTTP 500)", false, false),
            PageRetryGate::NoRetry
        );
        // The banner's Retry does.
        assert_eq!(
            page_retry_gate("api error (HTTP 500)", true, false),
            PageRetryGate::Proceed
        );
        // Nothing to retry while no error is showing.
        assert_eq!(page_retry_gate("", true, false), PageRetryGate::NoRetry);
    }

    #[test]
    fn page_retry_gate_blocks_while_a_page_is_in_flight() {
        assert_eq!(
            page_retry_gate("api error (HTTP 500)", true, true),
            PageRetryGate::InFlight
        );
    }
}
