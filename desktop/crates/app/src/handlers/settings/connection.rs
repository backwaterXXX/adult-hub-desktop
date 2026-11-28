//! Connection diagnostics: the probes behind Settings → Integrations and the
//! resolver/HTTP-trust installers. Shared types stay in `super`.
use super::*;

use adult_hub_client::{AdultHubClient, ServiceUrlPolicy, ServiceUrlValidation};
use std::sync::Arc;

use crate::playback::show_error;

/// Connection diagnostics shown in Settings → Integrations. Every probe
/// reports one of these states plus a short explanation, so the UI can never
/// imply success for a check that was skipped, timed out or never ran.
const CHECK_NOT_CHECKED: &str = "not-checked";
const CHECK_CHECKING: &str = "checking";
const CHECK_CONNECTED: &str = "connected";
const CHECK_PARTIAL: &str = "partial";
const CHECK_ERROR: &str = "error";
const CHECK_SKIPPED: &str = "not-configured";

struct Check {
    state: &'static str,
    detail: String,
}

impl Check {
    fn connected(detail: impl Into<String>) -> Self {
        Self {
            state: CHECK_CONNECTED,
            detail: detail.into(),
        }
    }

    fn error(detail: impl Into<String>) -> Self {
        Self {
            state: CHECK_ERROR,
            detail: redact_diagnostics(&detail.into()),
        }
    }

    fn skipped(detail: impl Into<String>) -> Self {
        Self {
            state: CHECK_SKIPPED,
            detail: detail.into(),
        }
    }
}

/// Diagnostic text must never carry credentials: image and stream URLs embed
/// `api_key=`, and transport errors echo the full request URL and auth headers.
fn redact_diagnostics(text: &str) -> String {
    const SECRETS: [&str; 5] = [
        "api_key",
        "apikey",
        "access_token",
        "authorization",
        "token",
    ];
    let lowered = text.to_ascii_lowercase();
    let lowered_bytes = lowered.as_bytes();
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let key = SECRETS
            .iter()
            .find(|key| lowered_bytes[index..].starts_with(key.as_bytes()));
        let Some(key) = key else {
            out.push(bytes[index]);
            index += 1;
            continue;
        };
        out.extend_from_slice(&bytes[index..index + key.len()]);
        index += key.len();
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
            out.push(bytes[index]);
            index += 1;
        }
        let value_form = index < bytes.len() && (bytes[index] == b'=' || bytes[index] == b':');
        if !value_form {
            continue;
        }
        out.push(bytes[index]);
        index += 1;
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
            out.push(bytes[index]);
            index += 1;
        }
        if index >= bytes.len() {
            continue;
        }
        if matches!(bytes[index], b'"' | b'\'') {
            let quote = bytes[index];
            out.push(quote);
            index += 1;
            out.extend_from_slice(b"[redacted]");
            while index < bytes.len() && bytes[index] != quote {
                index += 1;
            }
            continue;
        }
        out.extend_from_slice(b"[redacted]");
        if key.eq_ignore_ascii_case("authorization") {
            // Authorization values may contain several space-separated parts,
            // e.g. "Bearer <token>" or "MediaBrowser Client=..., Token=...".
            // Mask the whole header value, not just its first word.
            while index < bytes.len() && !matches!(bytes[index], b',' | b';' | b'\n' | b'\r') {
                index += 1;
            }
        } else {
            while index < bytes.len()
                && !matches!(
                    bytes[index],
                    b' ' | b'\t' | b'&' | b'"' | b'\'' | b',' | b';' | b')' | b'\n' | b'\r'
                )
            {
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Run a probe on its own thread and give up after `secs`, so a stalled socket
/// can never leave Settings hanging on "Checking…".
fn timed<T: Send + 'static>(
    secs: u64,
    probe: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(probe());
    });
    rx.recv_timeout(std::time::Duration::from_secs(secs))
        .map_err(|_| format!("no response within {secs}s"))
}

fn adult_hub_thumbnail_probe(
    client: &AdultHubClient,
    session: &adult_hub_storage::Session,
) -> Check {
    let page = match client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
        offset: Some(0),
        limit: Some(8),
        sort: Some("latest"),
        ..Default::default()
    }) {
        Ok(page) => page,
        Err(_) => return Check::error("Adult Hub image sample: failed to fetch videos"),
    };
    let items = page
        .items
        .into_iter()
        .map(adult_hub_client::TvItem::from)
        .collect::<Vec<_>>();
    let cards = items
        .iter()
        .take(5)
        .map(|item| crate::catalog::tv_item_to_card_for_server(item, &session.server_url))
        .collect::<Vec<_>>();
    if cards.is_empty() {
        return Check::skipped("Adult Hub image sample: no videos in response");
    }

    let mut loaded = 0;
    let mut without_url = 0;
    let mut failures: Vec<String> = Vec::new();
    for card in &cards {
        let candidates = [
            card.thumbnail_url.to_string(),
            card.fallback_thumbnail_url.to_string(),
            card.alternate_thumbnail_url.to_string(),
        ];
        let candidates = candidates
            .into_iter()
            .filter(|url| !url.is_empty())
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            without_url += 1;
            continue;
        }
        match fetch_any_fresh_image(&candidates, &session.access_token) {
            Ok(()) => loaded += 1,
            Err(failure) => failures.push(format!(
                "{label} ({stage})",
                label = failure.label(),
                stage = failure.stage()
            )),
        }
    }

    let failure_note = if failures.is_empty() {
        String::new()
    } else {
        let mut unique = failures
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let shown = unique
            .drain(..2.min(unique.len()))
            .collect::<Vec<_>>()
            .join("; ");
        let more = if !unique.is_empty() {
            format!("; +{} more", unique.len())
        } else {
            String::new()
        };
        format!(" — failures: {shown}{more}")
    };

    if loaded == cards.len() {
        Check::connected(format!(
            "Adult Hub image sample: loaded {loaded}/{} posters",
            cards.len()
        ))
    } else if loaded > 0 {
        Check {
            state: CHECK_PARTIAL,
            detail: format!(
                "Adult Hub image sample: partial failure, loaded {loaded}/{} posters; {without_url} without URL{failure_note}",
                cards.len()
            ),
        }
    } else {
        Check::error(format!(
            "Adult Hub image sample: failed for 0/{} posters; {without_url} without URL{failure_note}",
            cards.len()
        ))
    }
}

fn fetch_any_fresh_image(
    urls: &[String],
    token: &str,
) -> Result<(), crate::thumbnails::ThumbnailFailure> {
    let mut last = crate::thumbnails::ThumbnailFailure::Request;
    for url in urls {
        match fetch_fresh_image(url, token) {
            Ok(()) => return Ok(()),
            Err(failure) => last = failure,
        }
    }
    Err(last)
}

fn fetch_fresh_image(url: &str, token: &str) -> Result<(), crate::thumbnails::ThumbnailFailure> {
    match crate::thumbnails::probe_image(url, Some(token)) {
        Ok(()) => Ok(()),
        Err(failure) => {
            // An item whose image tag no longer matches the stored artwork fails
            // with 404 on the tagged URL but succeeds untagged; retry that
            // variant before reporting the tagged failure.
            let Ok(mut untagged) = url::Url::parse(url) else {
                return Err(failure);
            };
            let had_tag = untagged.query_pairs().any(|(key, _)| key == "tag");
            if !had_tag {
                return Err(failure);
            }
            let params = untagged
                .query_pairs()
                .filter(|(key, _)| key != "tag")
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>();
            untagged.set_query(None);
            if !params.is_empty() {
                untagged.query_pairs_mut().extend_pairs(params);
            }
            match crate::thumbnails::probe_image(untagged.as_str(), Some(token)) {
                Ok(()) => Ok(()),
                Err(_) => Err(failure),
            }
        }
    }
}

/// Probe the video service: reachability, one channel listing and one artwork
/// download. Returns the service check and the artwork check separately.
fn resolver_probe(resolver: &adult_hub_client::ResolverClient, base_url: &str) -> (Check, Check) {
    let categories = match resolver.get_categories(base_url) {
        Ok(categories) => categories,
        Err(error) => {
            return (
                Check::error(format!("Unavailable: {error}")),
                Check::skipped("Resolver image sample: skipped (no category listing)"),
            );
        }
    };
    let connection = Check::connected(format!("Connected (categories: {})", categories.len()));
    let Some(category) = categories.first() else {
        return (
            connection,
            Check::skipped("Resolver image sample: no categories available"),
        );
    };
    let videos = match resolver.get_category_videos(base_url, &category.id, 0, "latest", None) {
        Ok(videos) => videos,
        Err(error) => {
            return (
                connection,
                Check::error(format!("Resolver image sample: {error}")),
            );
        }
    };
    let Some(image_url) = videos
        .iter()
        .filter_map(|video| video.thumbnail.as_deref())
        .find_map(crate::thumbnails::resolve_resolver_thumbnail_url)
    else {
        return (
            connection,
            Check::skipped("Resolver image sample: no thumbnail in sample"),
        );
    };
    match crate::thumbnails::probe_image(&image_url, None) {
        Ok(()) => (connection, Check::connected("Resolver image sample: OK")),
        Err(failure) => (
            connection,
            Check::error(format!(
                "Resolver image sample: {stage} failed — {detail}",
                stage = failure.stage(),
                detail = failure.label()
            )),
        ),
    }
}

/// Ask the service for one real stream and range-probe it without downloading
/// the media. Kept separate from the availability checks: a server can answer
/// API requests while the actual video bytes are unreachable.
fn stream_access_probe(
    client: &AdultHubClient,
    session: Option<&adult_hub_storage::Session>,
) -> Check {
    let Some(_session) = session else {
        return Check::skipped("Stream probe skipped: not signed in");
    };
    let page = match client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
        offset: Some(0),
        limit: Some(1),
        sort: Some("latest"),
        ..Default::default()
    }) {
        Ok(page) => page,
        Err(error) => return Check::error(format!("Stream probe skipped: {error}")),
    };
    let Some(video) = page.items.first() else {
        return Check::skipped("Stream probe skipped: no catalog item to probe");
    };
    let sampled = video.title.clone();
    let descriptor = match client.get_playback_descriptor(&video.id) {
        Ok(descriptor) => descriptor,
        Err(error) => return Check::error(format!("Stream probe skipped: {error}")),
    };
    let (url, _method, headers) =
        match crate::playback::resolve_adult_hub_stream_target(client, &descriptor, None) {
            Ok(target) => target,
            Err(error) => return Check::error(redact_diagnostics(&error)),
        };
    match super::super::details::probe_remote_media_size_detailed(&url, &headers) {
        Ok(bytes) => Check::connected(format!(
            "Stream reachable: {} ({})",
            adult_hub_client::format_media_size(bytes),
            sampled
        )),
        Err(error) => Check::error(format!("Stream probe failed for \"{sampled}\": {error}")),
    }
}

/// Fold per-source checks into one surfaced state: an error dominates, a mix of
/// working and failing sources is partial, and nothing but skipped sources can
/// never report success.
fn merge_checks(parts: Vec<Check>) -> Check {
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

/// Run the whole diagnostic set on a background thread and publish one state
/// plus one explanation per check. Shared by the Settings "Test Connection"
/// button and the automatic check after saving a server address, so both
/// surfaces describe the same four checks: media server, video service, stream
/// access and artwork.
fn spawn_connection_diagnostics(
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
                    Err(elapsed) => {
                        Check::error(format!("Adult Hub server: timed out ({elapsed})"))
                    }
                    Ok(Err(error)) => Check::error(format!("Adult Hub server: {error}")),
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
                Err(elapsed) => Check::error(format!("Video service: timed out ({elapsed})")),
                Ok(Err(error)) => Check::error(format!("Video service: {error}")),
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
                        Err(elapsed) => {
                            Check::error(format!("Adult Hub artwork: timed out ({elapsed})"))
                        }
                        Ok(Err(error)) => Check::error(format!("Adult Hub artwork: {error}")),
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
                    Err(elapsed) => {
                        Check::error(format!("Video service artwork: timed out ({elapsed})"))
                    }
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
                    Err(elapsed) => Check::error(format!("Stream access: timed out ({elapsed})")),
                    Ok(Err(error)) => Check::error(format!("Stream access: {error}")),
                    Ok(Ok(check)) => check,
                }
            }
        };

        let checks = [server_check, service_check, stream_check, artwork_check];
        let diagnostics = checks
            .iter()
            .map(|check| format!("[{}] {}", check.state, redact_diagnostics(&check.detail)))
            .collect::<Vec<_>>()
            .join("\n");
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
            ui.set_thumbnail_check_failed(matches!(
                artwork_check.state,
                CHECK_ERROR | CHECK_PARTIAL
            ));
            ui.set_connection_diagnostics(diagnostics.into());
            ui.set_checking_connections(false);
            ui.set_status(
                if overall_failed {
                    "Connection check finished with failures"
                } else if overall_partial {
                    "Connection check finished: some sources incomplete"
                } else {
                    "Connection check passed"
                }
                .into(),
            );
            ui.set_status_color(if overall_failed {
                slint::Color::from_rgb_u8(224, 108, 117)
            } else {
                slint::Color::from_rgb_u8(140, 200, 160)
            });
        });
    });
}

/// Resolver address, connection diagnostics and the HTTP trust grants.
pub(super) fn install_settings_resolver_handlers(ui: &MainWindow, ctx: &AppContext) {
    let local_store = ctx.local_store.clone();
    let credential_store = ctx.credential_store.clone();
    let resolver = ctx.resolver.clone();
    let phash_coord = ctx.phash_coord.clone();

    // Save Resolver Base URL
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let credential_store = credential_store.clone();
        let phash_coord = phash_coord.clone();
        ui.on_save_resolver_url(move |url| {
            let Some(ui) = weak.upgrade() else { return };
            let mut trimmed = url.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() {
                match ServiceUrlPolicy::inspect(&trimmed, false) {
                    ServiceUrlValidation::Valid(service_url) => {
                        if !super::super::request_cleartext_consent(
                            &ui,
                            &local_store,
                            &service_url.normalized,
                            "resolver-save",
                        ) {
                            return;
                        }
                        trimmed = service_url.normalized;
                    }
                    ServiceUrlValidation::Invalid(error) => {
                        show_error(&ui, error);
                        return;
                    }
                }
            }
            let _ = local_store.set_setting("resolver_base_url", &trimmed);
            let _ = local_store.set_setting("resolver_url", &trimmed);
            crate::thumbnails::set_resolver_base_url(&trimmed);
            let session = credential_store.get().ok().flatten();
            crate::thumbnails::set_resolver_auth_token(
                session
                    .as_ref()
                    .map(|session| session.access_token.as_str()),
            );
            phash_coord.update_auth(&trimmed, session.as_ref().map(|s| s.access_token.as_str()));
            ui.set_resolver_url_input(trimmed.clone().into());
            ui.set_saved_resolver_url(trimmed.into());
            ui.set_resolver_url_dirty(false);
            ui.set_status("Video server URL updated".into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
            ui.invoke_test_resolver_connection();
        });
    }

    // 5. Test Connection (media server, video service, stream access, artwork)
    {
        let weak = ui.as_weak();
        let resolver = resolver.clone();
        let credential_store = credential_store.clone();
        let local_store = local_store.clone();
        ui.on_test_resolver_connection(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_checking_connections() {
                return;
            }
            // Only a configured video service is probed as such, never the
            // media server address.
            let mut url = ui
                .get_resolver_url_input()
                .trim()
                .trim_end_matches('/')
                .to_string();
            if url.is_empty() {
                url = local_store
                    .get_setting("resolver_base_url")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
            }
            if !url.is_empty() {
                match ServiceUrlPolicy::inspect(&url, false) {
                    ServiceUrlValidation::Valid(service_url) => {
                        if !super::super::request_cleartext_consent(
                            &ui,
                            &local_store,
                            &service_url.normalized,
                            "resolver-test",
                        ) {
                            return;
                        }
                        url = service_url.normalized;
                    }
                    ServiceUrlValidation::Invalid(error) => {
                        show_error(&ui, error);
                        return;
                    }
                }
            }
            let session = credential_store.get().ok().flatten();
            spawn_connection_diagnostics(weak.clone(), resolver.clone(), session, url);
        });
    }

    // Check both configured services and surface their results in Settings.
    {
        let weak = ui.as_weak();
        let resolver = resolver.clone();
        let credential_store = credential_store.clone();
        let local_store = local_store.clone();
        ui.on_check_connections(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_checking_connections() {
                return;
            }
            let session = credential_store.get().ok().flatten();
            if let Some(session) = session.as_ref()
                && !super::super::request_cleartext_consent(
                    &ui,
                    &local_store,
                    &session.server_url,
                    "check-connections",
                )
            {
                return;
            }

            let mut resolver_url = ui
                .get_resolver_url_input()
                .trim()
                .trim_end_matches('/')
                .to_string();
            if resolver_url.is_empty() {
                resolver_url = local_store
                    .get_setting("resolver_base_url")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
            }
            if !resolver_url.is_empty() {
                match ServiceUrlPolicy::inspect(&resolver_url, false) {
                    ServiceUrlValidation::Valid(service_url) => {
                        if !super::super::request_cleartext_consent(
                            &ui,
                            &local_store,
                            &service_url.normalized,
                            "check-connections",
                        ) {
                            return;
                        }
                        resolver_url = service_url.normalized;
                    }
                    ServiceUrlValidation::Invalid(error) => {
                        show_error(&ui, error);
                        return;
                    }
                }
            }

            spawn_connection_diagnostics(weak.clone(), resolver.clone(), session, resolver_url);
        });
    }

    // Remove a saved HTTP trust grant and stop using its configured services.
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let credential_store = credential_store.clone();
        let phash_coord = phash_coord.clone();
        ui.on_revoke_cleartext_http_origin(move |origin| {
            let Some(ui) = weak.upgrade() else { return };
            let origin = origin.to_string();
            if let Err(error) = local_store.revoke_cleartext_origin(&origin) {
                show_error(&ui, format!("Could not revoke HTTP consent: {error}"));
                return;
            }

            let session = credential_store.get().ok().flatten();
            let active_server_uses_origin = session.as_ref().is_some_and(|session| {
                matches!(
                    ServiceUrlPolicy::inspect(&session.server_url, false),
                    ServiceUrlValidation::Valid(ref url) if url.origin == origin
                )
            });
            let resolver_url = ui.get_resolver_url_input().to_string();
            let active_resolver_uses_origin = matches!(
                ServiceUrlPolicy::inspect(&resolver_url, false),
                ServiceUrlValidation::Valid(url) if url.origin == origin
            );

            if active_resolver_uses_origin {
                let _ = local_store.set_setting("resolver_base_url", "");
                let _ = local_store.set_setting("resolver_url", "");
                crate::thumbnails::set_resolver_base_url("");
                crate::thumbnails::set_resolver_auth_token(
                    session
                        .as_ref()
                        .map(|session| session.access_token.as_str()),
                );
                ui.set_resolver_url_input("".into());
                if !active_server_uses_origin {
                    let session_url = session
                        .as_ref()
                        .map(|session| session.server_url.as_str())
                        .unwrap_or_default();
                    crate::thumbnails::set_resolver_base_url(session_url);
                    crate::thumbnails::set_resolver_auth_token(
                        session
                            .as_ref()
                            .map(|session| session.access_token.as_str()),
                    );
                    phash_coord.update_auth(
                        session_url,
                        session
                            .as_ref()
                            .map(|session| session.access_token.as_str()),
                    );
                }
            }
            if active_server_uses_origin {
                ui.invoke_perform_logout();
            }

            super::super::refresh_approved_http_origins(&ui, &local_store);
            ui.set_status(format!("HTTP trust revoked for {origin}").into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_never_reveal_credentials() {
        // Regression: diagnostics strings are copied into the exported log and
        // shown in the expandable Settings section, so every credential form
        // the server uses has to be masked at the source.
        let text = "GET https://media.example/api/v1/artwork/poster.jpg?tag=abc&api_key=SECRET1 failed, headers Authorization: Bearer SECRET2, token: SECRET3";
        let redacted = redact_diagnostics(text);
        assert!(!redacted.contains("SECRET1"), "{redacted}");
        assert!(!redacted.contains("SECRET2"), "{redacted}");
        assert!(!redacted.contains("SECRET3"), "{redacted}");
        // The non-secret part of the diagnosis survives.
        assert!(redacted.contains("https://media.example/api/v1/artwork/poster.jpg"));
        assert!(redacted.contains("failed"), "{redacted}");
    }

    #[test]
    fn diagnostics_leave_plain_words_untouched() {
        let text = "Adult Hub server: connected (3 libraries), no token required";
        assert_eq!(redact_diagnostics(text), text);
    }

    #[test]
    fn diagnostics_redact_credentials_after_multibyte_text() {
        let text = "Błąd: stream failed · api_key=SECRET4";
        let redacted = redact_diagnostics(text);
        assert!(!redacted.contains("SECRET4"), "{redacted}");
        assert!(redacted.contains("Błąd: stream failed"), "{redacted}");
    }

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
}
