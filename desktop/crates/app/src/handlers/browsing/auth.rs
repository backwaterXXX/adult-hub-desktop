//! Sign-in and sign-out, including the post-login Home rebuild.
use super::*;

use crate::playback::show_error;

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
    let cached_catalog = ctx.catalog.cached_catalog.clone();

    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let credential_store = credential_store.clone();
        let reporter = reporter.clone();
        let phash_coord = phash_coord.clone();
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
                                let session_save = credential_store.save(session.clone());
                                reporter.set_auth(
                                    Some(session.server_url.clone()),
                                    Some(session.access_token.clone()),
                                );
                                crate::thumbnails::set_resolver_base_url(&session.server_url);
                                crate::thumbnails::set_resolver_auth_token(Some(&session.access_token));
                                phash_coord.update_auth(
                                    &session.server_url,
                                    Some(&session.access_token),
                                );
                                slint::invoke_from_event_loop(move || {
                                    let Some(ui) = weak.upgrade() else { return };
                                    ui.set_is_logged_in(true);
                                    ui.set_login_modal_visible(false);
                                    ui.set_login_modal_message("".into());
                                    ui.set_logged_in_user(session.username.into());
                                    ui.set_server_url_input(session.server_url.into());
                                    ui.invoke_filter_category("Latest".into());
                                    ui.set_active_screen("home".into());
                                    ui.invoke_refresh_home();
                                    let warning = session_save.err().map(|_| {
                                        "Could not save this session securely. You can use it until the app closes, then sign in again.".to_owned()
                                    });
                                    if let Some(message) = warning {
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
        let cached_catalog = cached_catalog.clone();
        let home_catalog = ctx.catalog.home_catalog.clone();
        let phash_coord = phash_coord.clone();
        let ctx_for_logout = ctx.clone();
        // Everything learned while browsing belongs to the previous account:
        // the saved view snapshots, the paging cursor, the filter choices, the
        // generation counters and the capability cache must not survive it.
        let catalog_views = state.catalog_views.clone();
        let catalog_paging = state.catalog_paging.clone();
        let catalog_filters = state.catalog_filters.clone();
        let catalog_generation = state.catalog_generation.clone();
        let search_debounce_generation = state.search_debounce_generation.clone();
        let performer_search_generation = state.performer_search_generation.clone();
        ui.on_perform_logout(move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = local_store.clear_session();
            let _ = credential_store.clear();
            reporter.set_auth(None, None);
            ctx_for_logout.clear_session_scoped_state();
            catalog_views.borrow_mut().clear();
            *catalog_paging
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = CatalogPageState::default();
            catalog_filters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            let _ = local_store.remove_setting(CATALOG_FILTERS_SETTING);
            let _ = local_store.remove_setting("home_shelves_cache_v1");
            // Invalidate every in-flight request from the previous session.
            catalog_generation.fetch_add(1, Ordering::SeqCst);
            search_debounce_generation.fetch_add(1, Ordering::SeqCst);
            performer_search_generation.fetch_add(1, Ordering::SeqCst);
            crate::thumbnails::set_resolver_auth_token(None);
            clear_home_categories_cache();
            phash_coord.update_auth("", None);
            home_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            let raw_items = Vec::new();
            let cards = raw_items.iter().map(tv_item_to_card).collect::<Vec<_>>();
            *cached_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = raw_items;
            ui.set_is_logged_in(false);
            ui.set_logged_in_user("".into());
            set_home_shelves(
                &ui,
                &[Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            );
            set_home_category_options(&ui, &[], &[]);
            ui.set_home_category_shelves(Rc::new(slint::VecModel::from(Vec::new())).into());
            set_home_discovery_shelves(&ui, Vec::new());
            ui.set_catalog_active_filter_count(0);
            sync_catalog_filters_to_ui(&ui, &ui.get_active_category(), &CatalogFilters::default());
            ui.set_catalog_extended_filters_available(true);
            set_catalog(&ui, cards);
            ui.set_status("Logged out".into());
            ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
        });
    }
}
