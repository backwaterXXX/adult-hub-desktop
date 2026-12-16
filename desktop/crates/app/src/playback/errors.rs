//! User-facing playback failures: toast, error screen and session expiry.

use crate::MainWindow;

pub fn show_error(ui: &MainWindow, message: impl Into<slint::SharedString>) {
    let msg = message.into();
    crate::diagnostics::GLOBAL_LOG.e("UI", msg.as_str());
    ui.set_is_switching_movie(false);
    ui.set_is_changing_quality(false);
    if ui.get_active_screen() == "player" {
        ui.set_player_media_loaded(false);
        ui.set_player_controls_visible(true);
        ui.set_player_more_controls_visible(false);
        ui.set_player_error_message(msg.clone());
        ui.set_player_error_details("".into());
        ui.set_player_error_details_visible(false);
    } else {
        // Startup errors (for example, a missing system graphics runtime)
        // must be visible even when the player screen is not open.
        ui.set_toast_message(msg.clone());
        ui.set_toast_type("error".into());
        ui.set_toast_action_text("".into());
        ui.set_toast_visible(true);
    }
    ui.set_status(msg);
    ui.set_status_color(slint::Color::from_rgb_u8(255, 118, 118));
}

pub fn show_playback_error(
    ui: &MainWindow,
    short_message: impl Into<slint::SharedString>,
    detail: impl Into<slint::SharedString>,
) {
    let short = short_message.into();
    let det = detail.into();
    crate::diagnostics::GLOBAL_LOG.e("Playback", &format!("{short}: {det}"));
    ui.set_is_switching_movie(false);
    ui.set_is_changing_quality(false);
    if ui.get_active_screen() == "player" {
        ui.set_player_media_loaded(false);
        ui.set_player_controls_visible(true);
        ui.set_player_more_controls_visible(false);
        ui.set_player_error_message(short.clone());
        ui.set_player_error_details(det);
        ui.set_player_error_details_visible(false);
    } else {
        ui.set_toast_message(short.clone());
        ui.set_toast_type("error".into());
        ui.set_toast_action_text("".into());
        ui.set_toast_visible(true);
    }
    ui.set_status(short);
    ui.set_status_color(slint::Color::from_rgb_u8(255, 118, 118));
}

pub(crate) fn show_session_expired_prompt(ui: &MainWindow) {
    ui.set_is_logged_in(false);
    ui.set_login_modal_visible(true);
    ui.set_login_modal_message("Session expired (401 Unauthorized). Please sign in again.".into());
    ui.set_toast_message("Session expired. Please reconnect.".into());
    ui.set_toast_type("warning".into());
    ui.set_toast_action_text("Sign In".into());
    ui.set_toast_visible(true);
}

pub fn format_safe_adult_hub_error(err: &adult_hub_client::AdultHubError) -> String {
    match err {
        adult_hub_client::AdultHubError::Unauthorized { message, .. } => {
            format!("Session unauthorized: {message}")
        }
        adult_hub_client::AdultHubError::NotFound(msg) => format!("Item not found: {msg}"),
        adult_hub_client::AdultHubError::RateLimited(msg) => format!("Rate limited: {msg}"),
        adult_hub_client::AdultHubError::OriginMismatch { expected, actual } => {
            format!("Origin mismatch: expected {expected}, got {actual}")
        }
        adult_hub_client::AdultHubError::InvalidUrl(_) => "Invalid stream URL".to_string(),
        adult_hub_client::AdultHubError::LegacyAdminRedirect { status, .. } => {
            format!("Endpoint not available here (HTTP {status} redirect)")
        }
        adult_hub_client::AdultHubError::Api {
            status, message, ..
        } => {
            format!("API error (HTTP {status}): {message}")
        }
        adult_hub_client::AdultHubError::Http(e) => {
            if let Some(status) = e.status() {
                format!("HTTP error {status}")
            } else {
                "Network request failed".to_string()
            }
        }
        adult_hub_client::AdultHubError::Serialization(_) => "Invalid response format".to_string(),
        adult_hub_client::AdultHubError::Conflict(msg) => format!("Conflict: {msg}"),
        adult_hub_client::AdultHubError::PayloadTooLarge { limit } => {
            format!("Response too large (exceeded {limit} bytes)")
        }
        adult_hub_client::AdultHubError::Io(e) => {
            format!("I/O error: {e}")
        }
    }
}
