//! Favorite / watched toggles and the profile filters.

use crate::MainWindow;
use crate::catalog::set_catalog;
use crate::catalog::tv_item_to_card;
use crate::context::AppContext;
use crate::playback::show_error;
use slint::ComponentHandle;

/// Favorite/played toggles, which update the record and the open screen at once.
pub(super) fn install_detail_flag_handlers(ui: &MainWindow, ctx: &AppContext) {
    let local_store = ctx.local_store.clone();
    let credential_store = ctx.credential_store.clone();
    let cached_catalog = ctx.catalog.cached_catalog.clone();
    let home_catalog = ctx.catalog.home_catalog.clone();
    let current_item = ctx.playback.current_playing_item.clone();

    {
        let weak = ui.as_weak();
        let cached_catalog = cached_catalog.clone();
        let credential_store = credential_store.clone();
        let detail_fav_in_flight = adult_hub_client::InFlightGuard::new();
        ui.on_toggle_detail_favorite(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let id = id.to_string();
            let new_fav = !ui.get_detail_is_favorite();
            let Some(slot) = detail_fav_in_flight.acquire(&id) else {
                log::debug!(
                    "Favorite toggle for {id} is already in-flight; ignoring duplicate click"
                );
                return;
            };

            let Some(session) = credential_store.get().ok().flatten() else {
                drop(slot);
                ui.set_status("Sign in to Adult Hub to change favorites".into());
                ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                return;
            };

            let item_id = id.clone();
            let weak = weak.clone();
            let cached_catalog = cached_catalog.clone();

            std::thread::spawn(move || {
                let client = match adult_hub_client::AdultHubClient::new(&session.server_url) {
                    Ok(c) => c.with_token(&session.access_token),
                    Err(e) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_status(format!("Adult Hub client error: {e}").into());
                                ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                            }
                            drop(slot);
                        });
                        return;
                    }
                };

                let res = if new_fav {
                    client.add_favorite(&item_id)
                } else {
                    client.remove_favorite(&item_id)
                };

                match res {
                    Ok(resp) => {
                        let actual_fav = resp.is_favorite;
                        let canonical_vid = resp.video_id;
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_detail_is_favorite(actual_fav);
                                let mut list = cached_catalog
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                for item in list.iter_mut() {
                                    if item.id == item_id
                                        || canonical_vid.as_deref() == Some(&item.id)
                                    {
                                        item.is_favorite = actual_fav;
                                    }
                                }
                                let cards = list.iter().map(tv_item_to_card).collect::<Vec<_>>();
                                drop(list);
                                set_catalog(&ui, cards);
                                ui.set_status(
                                    if actual_fav {
                                        "Added to favorites"
                                    } else {
                                        "Removed from favorites"
                                    }
                                    .into(),
                                );
                                ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
                            }
                            drop(slot);
                        });
                    }
                    Err(err) => {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_status(format!("Could not update favorite: {err}").into());
                                ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                            }
                            drop(slot);
                        });
                    }
                }
            });
        });
    }

    // Favorite the currently playing item without leaving the player.
    {
        let weak = ui.as_weak();
        let current_item = current_item.clone();
        let cached_catalog = cached_catalog.clone();
        let home_catalog = home_catalog.clone();
        let credential_store = credential_store.clone();
        let player_fav_in_flight = adult_hub_client::InFlightGuard::new();
        ui.on_toggle_player_favorite(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(item) = current_item
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
            else {
                show_error(&ui, "No active item to favorite");
                return;
            };

            {
                let Some(slot) = player_fav_in_flight.acquire(&item.id) else {
                    log::debug!(
                        "Player favorite toggle for {} is already in-flight",
                        item.id
                    );
                    return;
                };

                let Some(session) = credential_store.get().ok().flatten() else {
                    drop(slot);
                    show_error(&ui, "Sign in to Adult Hub to change favorites");
                    return;
                };

                let new_favorite = !item.is_favorite;
                let item_id = item.id.clone();
                let weak = weak.clone();
                let current_item = current_item.clone();
                let cached_catalog = cached_catalog.clone();
                let home_catalog = home_catalog.clone();

                std::thread::spawn(move || {
                    let _slot = slot;
                    let client = match adult_hub_client::AdultHubClient::new(&session.server_url) {
                        Ok(c) => c.with_token(&session.access_token),
                        Err(e) => {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = weak.upgrade() {
                                    ui.set_status(format!("Adult Hub client error: {e}").into());
                                    ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                                }
                            });
                            return;
                        }
                    };

                    let res = if new_favorite {
                        client.add_favorite(&item_id)
                    } else {
                        client.remove_favorite(&item_id)
                    };

                    match res {
                        Ok(resp) => {
                            let actual_fav = resp.is_favorite;
                            let canonical_vid = resp.video_id;
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = weak.upgrade() {
                                    ui.set_player_is_favorite(actual_fav);
                                    if let Some(ci) = current_item
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .as_mut()
                                    {
                                        if ci.id == item_id
                                            || canonical_vid.as_deref() == Some(&ci.id)
                                        {
                                            ci.is_favorite = actual_fav;
                                        }
                                    }
                                    for catalog in [&cached_catalog, &home_catalog] {
                                        if let Ok(mut items) = catalog.lock() {
                                            for it in items.iter_mut() {
                                                if it.id == item_id
                                                    || canonical_vid.as_deref() == Some(&it.id)
                                                {
                                                    it.is_favorite = actual_fav;
                                                }
                                            }
                                        }
                                    }
                                    let catalog = cached_catalog
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    set_catalog(&ui, catalog.iter().map(tv_item_to_card).collect());
                                    ui.set_status(
                                        if actual_fav {
                                            "Added to favorites"
                                        } else {
                                            "Removed from favorites"
                                        }
                                        .into(),
                                    );
                                    ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
                                    ui.invoke_refresh_home();
                                }
                            });
                        }
                        Err(err) => {
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = weak.upgrade() {
                                    ui.set_status(
                                        format!("Could not update favorite: {err}").into(),
                                    );
                                    ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                                    ui.invoke_refresh_home();
                                }
                            });
                        }
                    }
                });
            }
        });
    }

    // 4. Toggle Detail Played
    {
        let weak = ui.as_weak();
        let cached_catalog = cached_catalog.clone();
        let local_store = local_store.clone();
        ui.on_toggle_detail_played(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            let id = id.to_string();
            let new_played = !ui.get_detail_is_played();
            ui.set_detail_is_played(new_played);

            let mut list = cached_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(item) = list.iter_mut().find(|i| i.id == id) {
                item.is_played = new_played;
            }
            let cards = list.iter().map(tv_item_to_card).collect::<Vec<_>>();
            drop(list);
            set_catalog(&ui, cards);

            // Only marking an item as watched clears the saved position.
            // Un-marking must not discard resume progress.
            if new_played {
                let _ = local_store.save_progress("local", &id, 0, 0);
            }
            if id.starts_with("telegram:") {
                let prov_id = id.strip_prefix("telegram:").unwrap_or(&id);
                let _ = local_store.mark_telegram_played(prov_id, new_played, None, None, None);
            }
        });
    }
}

/// Profile links from the Details screen.
pub(super) fn install_detail_profile_handlers(ui: &MainWindow) {
    // Select Performer (Direct to Performer Profile Screen)
    {
        let weak = ui.as_weak();
        ui.on_select_performer(move |performer| {
            let Some(ui) = weak.upgrade() else { return };
            ui.invoke_open_performer_profile(performer);
        });
    }

    // 7. Select Studio (Direct to Studio Details Screen)
    {
        let weak = ui.as_weak();
        ui.on_select_studio(move |studio| {
            let Some(ui) = weak.upgrade() else { return };
            ui.invoke_open_studio_profile(studio);
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_details_favorite_in_flight_guard_prevents_duplicate_actions() {
        use adult_hub_client::InFlightGuard;
        let guard = InFlightGuard::new();
        let item_id = "telegram:-100123:456:789";

        assert!(!guard.is_in_flight(item_id));

        // First click acquires slot
        let slot1 = guard.acquire(item_id);
        assert!(slot1.is_some());
        assert!(guard.is_in_flight(item_id));

        // Rapid second click for same item fails to acquire
        let slot2 = guard.acquire(item_id);
        assert!(slot2.is_none());
        assert!(guard.is_in_flight(item_id));

        // Different item can still acquire independently
        let other_slot = guard.acquire("telegram:-100999:111:222");
        assert!(other_slot.is_some());

        // When first slot is dropped (async operation completes), slot is freed
        drop(slot1);
        assert!(!guard.is_in_flight(item_id));

        // Subsequent click for first item can now acquire successfully
        let slot3 = guard.acquire(item_id);
        assert!(slot3.is_some());
        assert!(guard.is_in_flight(item_id));
    }
}
