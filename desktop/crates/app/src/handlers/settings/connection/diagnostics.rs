//! Running every probe off the UI thread and publishing one report.

use super::super::*;
use super::checks::{
    CHECK_CHECKING, CHECK_ERROR, CHECK_PARTIAL, CHECK_SKIPPED, Check, merge_checks, overall_status,
    probe_error_check, thumbnail_check_failed, timed_out_check,
};
use super::probes::{adult_hub_thumbnail_probe, resolver_probe, stream_access_probe, timed};
use super::redact::redact_diagnostics;
use adult_hub_client::AdultHubClient;
use std::sync::Arc;

/// One line per check, credentials already stripped: this is the text Settings
/// shows and the support log keeps.
pub(super) fn diagnostics_report(checks: &[Check]) -> String {
    checks
        .iter()
        .map(|check| format!("[{}] {}", check.state, redact_diagnostics(&check.detail)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Run the whole diagnostic set on a background thread and publish one state
/// plus one explanation per check. Shared by the Settings "Test Connection"
/// button and the automatic check after saving a server address, so both
/// surfaces describe the same four checks: media server, video service, stream
/// access and artwork.
pub(super) fn spawn_connection_diagnostics(
    weak: slint::Weak<MainWindow>,
    resolver: Arc<adult_hub_client::ResolverClient>,
    session: Option<adult_hub_storage::Session>,
    resolver_url: String,
) {
    let Some(ui) = weak.upgrade() else { return };
    if ui.get_checking_connections() {
        return;
    }
    let (server_state, server_detail) = if session.is_some() {
        (CHECK_CHECKING, "Checking…".to_string())
    } else {
        (CHECK_SKIPPED, "Not signed in".to_string())
    };
    let (resolver_state, resolver_detail) = if resolver_url.is_empty() {
        (CHECK_SKIPPED, "No video service configured".to_string())
    } else {
        (CHECK_CHECKING, "Checking…".to_string())
    };
    ui.set_checking_connections(true);
    ui.set_server_connection_state(server_state.into());
    ui.set_server_connection_status(server_detail.into());
    ui.set_resolver_connection_state(resolver_state.into());
    ui.set_resolver_connection_status(resolver_detail.into());
    ui.set_artwork_connection_state(CHECK_CHECKING.into());
    ui.set_stream_connection_state(CHECK_CHECKING.into());
    ui.set_thumbnail_check_status("Checking artwork samples…".into());
    ui.set_stream_check_status("Checking stream access…".into());
    ui.set_thumbnail_check_failed(false);
    ui.set_connection_diagnostics(String::new().into());

    std::thread::spawn(move || {
        let server_check = match session.clone() {
            None => Check::skipped("Adult Hub server: not signed in"),
            Some(session) => {
                let server_url = session.server_url.clone();
                let access_token = session.access_token.clone();
                match timed(20, move || {
                    AdultHubClient::new(&server_url)
                        .map(|client| client.with_token(&access_token))
                        .and_then(|client| {
                            client.get_categories(&adult_hub_client::CatalogTaxonomyQuery {
                                offset: Some(0),
                                limit: Some(1),
                                q: None,
                            })
                        })
                        .map(|response| response.total_count)
                        .map_err(|error| error.to_string())
                }) {
                    Err(elapsed) => timed_out_check("Adult Hub server", &elapsed),
                    Ok(Err(error)) => probe_error_check("Adult Hub server", &error),
                    Ok(Ok(count)) => Check::connected(format!(
                        "Adult Hub server: connected ({count} categories)"
                    )),
                }
            }
        };

        let service_check = if resolver_url.is_empty() {
            Check::skipped("Video service: not configured")
        } else {
            let probe_resolver = resolver.clone();
            let url = resolver_url.clone();
            match timed(20, move || {
                probe_resolver
                    .get_categories(&url)
                    .map(|categories| categories.len())
                    .map_err(|error| error.to_string())
            }) {
                Err(elapsed) => timed_out_check("Video service", &elapsed),
                Ok(Err(error)) => probe_error_check("Video service", &error),
                Ok(Ok(count)) => {
                    Check::connected(format!("Video service: connected ({count} categories)"))
                }
            }
        };

        let artwork_check = {
            let server_art = session.as_ref().map_or_else(
                || Check::skipped("Adult Hub artwork: not signed in"),
                |session| {
                    let server_url = session.server_url.clone();
                    let access_token = session.access_token.clone();
                    let session = session.clone();
                    match timed(25, move || {
                        AdultHubClient::new(&server_url)
                            .map(|client| client.with_token(&access_token))
                            .map(|client| adult_hub_thumbnail_probe(&client, &session))
                    }) {
                        Err(elapsed) => timed_out_check("Adult Hub artwork", &elapsed),
                        Ok(Err(error)) => {
                            probe_error_check("Adult Hub artwork", &error.to_string())
                        }
                        Ok(Ok(check)) => check,
                    }
                },
            );
            let resolver_art = if resolver_url.is_empty() {
                Check::skipped("Video service artwork: not configured")
            } else {
                let probe_resolver = resolver.clone();
                let url = resolver_url.clone();
                match timed(25, move || resolver_probe(&probe_resolver, &url).1) {
                    Err(elapsed) => timed_out_check("Video service artwork", &elapsed),
                    Ok(check) => check,
                }
            };
            merge_checks(vec![server_art, resolver_art])
        };

        let stream_check = match session.as_ref() {
            None => Check::skipped("Stream access: not signed in"),
            Some(session) => {
                let server_url = session.server_url.clone();
                let access_token = session.access_token.clone();
                let session = session.clone();
                match timed(30, move || {
                    AdultHubClient::new(&server_url)
                        .map(|client| client.with_token(&access_token))
                        .map(|client| stream_access_probe(&client, Some(&session)))
                }) {
                    Err(elapsed) => timed_out_check("Stream access", &elapsed),
                    Ok(Err(error)) => probe_error_check("Stream access", &error.to_string()),
                    Ok(Ok(check)) => check,
                }
            }
        };

        let checks = [server_check, service_check, stream_check, artwork_check];
        let diagnostics = diagnostics_report(&checks);
        let overall_failed = checks.iter().any(|check| check.state == CHECK_ERROR);
        let overall_partial = checks.iter().any(|check| check.state == CHECK_PARTIAL);

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut iter = checks.into_iter();
            let (server_check, service_check, stream_check, artwork_check) = (
                iter.next().unwrap(),
                iter.next().unwrap(),
                iter.next().unwrap(),
                iter.next().unwrap(),
            );
            ui.set_server_connection_state(server_check.state.into());
            ui.set_server_connection_status(server_check.detail.into());
            ui.set_resolver_connection_state(service_check.state.into());
            ui.set_resolver_connection_status(service_check.detail.into());
            ui.set_stream_connection_state(stream_check.state.into());
            ui.set_stream_check_status(stream_check.detail.into());
            ui.set_artwork_connection_state(artwork_check.state.into());
            ui.set_thumbnail_check_status(artwork_check.detail.into());
            ui.set_thumbnail_check_failed(thumbnail_check_failed(artwork_check.state));
            ui.set_connection_diagnostics(diagnostics.into());
            ui.set_checking_connections(false);
            ui.set_status(overall_status(overall_failed, overall_partial).into());
            ui.set_status_color(if overall_failed {
                slint::Color::from_rgb_u8(224, 108, 117)
            } else {
                slint::Color::from_rgb_u8(140, 200, 160)
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_diagnostics_report_labels_each_check_and_redacts_secrets() {
        let report = diagnostics_report(&[
            Check::connected("Adult Hub server: connected (3 categories)"),
            Check::error("Resolver artwork: GET https://media.example/x?api_key=SECRET), failed"),
            Check::skipped("Stream access: not signed in"),
        ]);
        let lines = report.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 3, "{report}");
        assert_eq!(
            lines[0],
            "[connected] Adult Hub server: connected (3 categories)"
        );
        assert!(lines[1].starts_with("[error] Resolver artwork: GET https://media.example/x?"));
        assert!(lines[1].contains("[redacted]"), "{report}");
        assert!(!lines[1].contains("SECRET"), "{report}");
        assert_eq!(lines[2], "[not-configured] Stream access: not signed in");
        // No checks at all must not invent a line.
        assert_eq!(diagnostics_report(&[]), "");
    }
}
