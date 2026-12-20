//! Sign-in and sign-out, including the post-login Home rebuild.
use super::*;

use crate::context::SessionIdentity;
use crate::playback::show_error;
use crate::reporter::FINAL_PROGRESS_TIMEOUT;

/// Sign-in and sign-out, including the post-login Home rebuild.
pub(super) fn install_auth_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    state: &BrowsingHandlerState,
) {
    let local_store = ctx.local_store.clone();
    let credential_store = ctx.credential_store.clone();
    let reporter = ctx.reporter.clone();
    let phash_coord = ctx.phash_coord.clone();

    // Every sign-in attempt is numbered. The number decides nothing about the
    // session itself — the credential store does — but a superseded attempt
    // must not shout its failure over the sign-in that replaced it, and a
    // sign-out must silence an attempt that is still in flight.
    let login_attempts = Arc::new(AtomicU64::new(0));

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let credential_store = credential_store.clone();
        let reporter = reporter.clone();
        let phash_coord = phash_coord.clone();
        let login_attempts = login_attempts.clone();
        let ctx_for_login = ctx.clone();
        let session_scoped = state.session_scoped();
        let catalog_views = state.catalog_views.clone();
        ui.on_perform_login(move |server_url, username, password| {
            let Some(ui) = weak.upgrade() else { return };
            let server_url = server_url.trim().to_string();
            let username = username.trim().to_string();
            let password = password.to_string();

            if server_url.is_empty() {
                show_error(&ui, "Server address cannot be empty");
                return;
            }

            match ServiceUrlPolicy::inspect(&server_url, false) {
                ServiceUrlValidation::Valid(service_url) => {
                    if !super::super::request_cleartext_consent(
                        &ui,
                        &local_store,
                        &service_url.normalized,
                        "login",
                    ) {
                        return;
                    }
                    let normalized = service_url.normalized;
                    let weak = weak.clone();
                    let credential_store = credential_store.clone();
                    let local_store = local_store.clone();
                    let reporter = reporter.clone();
                    let phash_coord = phash_coord.clone();
                    let ctx_for_login = ctx_for_login.clone();
                    let session_scoped = session_scoped.clone();
                    let login_attempts = login_attempts.clone();
                    // Stamped on the UI thread, so attempt order is click order.
                    let attempt = login_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    // Saved view snapshots belong to the account being replaced.
                    // They hold UI models, so they cannot travel to the worker;
                    // clearing them here costs nothing and keeps them out of it.
                    catalog_views.borrow_mut().clear();
                    // The store the attempt starts from: its result is written
                    // only while the store still holds exactly this.
                    let previous_session = credential_store.get().ok().flatten();
                    ui.set_status("Connecting to server...".into());
                    ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
                    std::thread::spawn(move || {
                        let device_id = local_store.get_or_create_device_id().ok();
                        match AdultHubClient::new(&normalized).and_then(|client| {
                            client.login_with_device(
                                &username, &password, Some("Desktop"), device_id.as_deref(),
                            )
                        })
                        {
                            Ok(auth) => {
                                let session = Session {
                                    server_url: normalized.clone(),
                                    user_id: auth.user.id.clone(),
                                    username: auth.user.username.clone(),
                                    access_token: auth.access_token.clone(),
                                    server_name: "Adult Hub".into(),
                                    refresh_token: Some(auth.refresh_token.clone()),
                                };
                                // Credentials are written before anything is
                                // shown, and only while the store still holds
                                // what it held when this attempt started: a
                                // later sign-in wins instead of being silently
                                // overwritten by this slower one.
                                let save_warning = match credential_store
                                    .save_if_unchanged(previous_session.as_ref(), session.clone())
                                {
                                    Ok(true) => None,
                                    Ok(false) => {
                                        log::info!(
                                            "Discarding sign-in attempt {attempt}: a newer session is already in place"
                                        );
                                        return;
                                    }
                                    Err(_) => Some(
                                        "Could not save this session securely. You can use it until the app closes, then sign in again.".to_owned()
                                    ),
                                };
                                slint::invoke_from_event_loop(move || {
                                    let Some(ui) = weak.upgrade() else { return };
                                    // The attempt that actually owns the
                                    // credential store owns the screen. Asking
                                    // the store (rather than a counter) settles
                                    // both race orders: the write that won
                                    // publishes, and the one that was refused
                                    // stays silent — including after a sign-out,
                                    // which leaves the store empty.
                                    let owns_store = credential_store
                                        .get()
                                        .ok()
                                        .flatten()
                                        .is_some_and(|current| {
                                            current.access_token == session.access_token
                                        });
                                    if !owns_store {
                                        log::info!(
                                            "Discarding sign-in attempt {attempt}: it no longer owns the stored session"
                                        );
                                        return;
                                    }
                                    // A sign-in can happen with no sign-out
                                    // before it (an expired token leaves the
                                    // previous account on screen), so the
                                    // takeover resets the session here: the new
                                    // generation is live *before* anything of
                                    // the new account is shown, and before the
                                    // Home refresh below is stamped.
                                    ctx_for_login.begin_session(SessionIdentity::new(
                                        session.server_url.clone(),
                                        session.username.clone(),
                                    ));
                                    reset_shared_browser_state(&ui, &ctx_for_login, &session_scoped);
                                    reporter.set_auth(
                                        Some(session.server_url.clone()),
                                        Some(session.access_token.clone()),
                                    );
                                    crate::thumbnails::set_resolver_base_url(&session.server_url);
                                    crate::thumbnails::set_resolver_auth_token(Some(
                                        &session.access_token,
                                    ));
                                    phash_coord.update_auth(
                                        &session.server_url,
                                        Some(&session.access_token),
                                    );
                                    ui.set_is_logged_in(true);
                                    ui.set_login_modal_visible(false);
                                    ui.set_login_modal_message("".into());
                                    ui.set_logged_in_user(session.username.into());
                                    ui.set_server_url_input(session.server_url.into());
                                    ui.invoke_filter_category("Latest".into());
                                    ui.set_active_screen("home".into());
                                    ui.invoke_refresh_home();
                                    if let Some(message) = save_warning {
                                        ui.set_status(message.clone().into());
                                        ui.set_status_color(slint::Color::from_rgb_u8(255, 190, 90));
                                        ui.set_toast_message(message.into());
                                        ui.set_toast_type("warning".into());
                                    } else {
                                        ui.set_status("Logged in successfully".into());
                                        ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
                                        ui.set_toast_message("Connected to Adult Hub successfully!".into());
                                        ui.set_toast_type("success".into());
                                    }
                                    ui.set_toast_action_text("".into());
                                    ui.set_toast_visible(true);
                                })
                                .ok();
                            }
                            Err(error) => {
                                slint::invoke_from_event_loop(move || {
                                    let Some(ui) = weak.upgrade() else { return };
                                    // A superseded attempt must not shout over
                                    // the sign-in that replaced it.
                                    if login_attempts.load(Ordering::SeqCst) != attempt {
                                        return;
                                    }
                                    show_error(&ui, format!("Login failed: {error}"));
                                    ui.set_login_modal_message(
                                        format!("Login failed: {error}").into(),
                                    );
                                    ui.set_toast_message(format!("Login failed: {error}").into());
                                    ui.set_toast_type("error".into());
                                    ui.set_toast_action_text("".into());
                                    ui.set_toast_visible(true);
                                })
                                .ok();
                            }
                        }
                    });
                }
                ServiceUrlValidation::Invalid(err) => {
                    show_error(&ui, err);
                }
            }
        });
    }

    // 3. Perform Logout
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let credential_store = credential_store.clone();
        let reporter = reporter.clone();
        let phash_coord = phash_coord.clone();
        let login_attempts = login_attempts.clone();
        let ctx_for_logout = ctx.clone();
        let state_for_logout = state.clone();
        ui.on_perform_logout(move || {
            let Some(ui) = weak.upgrade() else { return };
            // A sign-in that is still in flight must not report anything over
            // this sign-out: its attempt number is stale from here on, and its
            // publish step finds an empty credential store and stays silent.
            login_attempts.fetch_add(1, Ordering::SeqCst);
            // Playback stops *before* the session is dropped: the last position
            // is saved for the account that was watching, not for whoever signs
            // in next. The write gets a short deadline — a broken server or a
            // slow network must never keep the user signed in.
            crate::playback::stop_active_playback_for_navigation(
                &ui,
                ctx_for_logout.player.as_deref(),
                &reporter,
                &ctx_for_logout.session_ctrl,
                &ctx_for_logout.playback.current_playing_item,
                Some(&ctx_for_logout.playback_quality_sink()),
                Some(&ctx_for_logout.playback.seek),
            );
            if !reporter.flush_blocking(FINAL_PROGRESS_TIMEOUT) {
                log::warn!("Final watch progress was not confirmed before signing out");
            }
            // Credentials go next: nothing may be shown for a session the
            // store no longer holds.
            let _ = local_store.clear_session();
            let _ = credential_store.clear();
            reporter.set_auth(None, None);
            // Ends the session generation, which invalidates every Home refresh
            // and catalog request that is still running, and drops everything
            // learned for this account.
            ctx_for_logout.end_session();
            reset_browser_state_for_session_change(&ui, &ctx_for_logout, &state_for_logout);
            crate::thumbnails::set_resolver_auth_token(None);
            phash_coord.update_auth("", None);
            ui.set_is_logged_in(false);
            ui.set_logged_in_user("".into());
            ui.set_status("Logged out".into());
            ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
        });
    }
}
