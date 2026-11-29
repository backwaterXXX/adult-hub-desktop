//! Resolver address, connection diagnostics and the HTTP trust grants.

use super::super::super::*;
use super::diagnostics::spawn_connection_diagnostics;
use super::urls::{normalize_resolver_url, resolver_url_or_saved, validate_resolver_url};
use crate::playback::show_error;
use adult_hub_client::{ServiceUrlPolicy, ServiceUrlValidation};
use slint::ComponentHandle;

/// Resolver address, connection diagnostics and the HTTP trust grants.
pub(crate) fn install_settings_resolver_handlers(ui: &MainWindow, ctx: &AppContext) {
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
            let mut trimmed = normalize_resolver_url(&url);
            match validate_resolver_url(&trimmed) {
                Ok(Some(normalized)) => {
                    if !super::super::super::request_cleartext_consent(
                        &ui,
                        &local_store,
                        &normalized,
                        "resolver-save",
                    ) {
                        return;
                    }
                    trimmed = normalized;
                }
                Ok(None) => {}
                Err(error) => {
                    show_error(&ui, error);
                    return;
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
            let saved = local_store.get_setting("resolver_base_url").ok().flatten();
            let typed = ui.get_resolver_url_input();
            let mut url = resolver_url_or_saved(typed.as_str(), saved);
            match validate_resolver_url(&url) {
                Ok(Some(normalized)) => {
                    if !super::super::super::request_cleartext_consent(
                        &ui,
                        &local_store,
                        &normalized,
                        "resolver-test",
                    ) {
                        return;
                    }
                    url = normalized;
                }
                Ok(None) => {}
                Err(error) => {
                    show_error(&ui, error);
                    return;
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
                && !super::super::super::request_cleartext_consent(
                    &ui,
                    &local_store,
                    &session.server_url,
                    "check-connections",
                )
            {
                return;
            }

            let saved = local_store.get_setting("resolver_base_url").ok().flatten();
            let typed = ui.get_resolver_url_input();
            let mut resolver_url = resolver_url_or_saved(typed.as_str(), saved);
            match validate_resolver_url(&resolver_url) {
                Ok(Some(normalized)) => {
                    if !super::super::super::request_cleartext_consent(
                        &ui,
                        &local_store,
                        &normalized,
                        "check-connections",
                    ) {
                        return;
                    }
                    resolver_url = normalized;
                }
                Ok(None) => {}
                Err(error) => {
                    show_error(&ui, error);
                    return;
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

            super::super::super::refresh_approved_http_origins(&ui, &local_store);
            ui.set_status(format!("HTTP trust revoked for {origin}").into());
            ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
        });
    }
}
