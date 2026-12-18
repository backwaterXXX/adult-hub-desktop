//! Opening the detail screen for a catalogue row.

use crate::MainWindow;
use crate::context::AppContext;
use crate::playback::show_error;
use adult_hub_client::TvItem;
use slint::ComponentHandle;

use super::artwork::{
    spawn_detail_backdrop_fetch, spawn_detail_refresh, spawn_detail_size_probe,
    spawn_detail_thumbnail_refresh,
};
use super::performers::spawn_detail_performer_images;
use super::related::spawn_similar_items_fetch;
use super::render::{build_detail_artwork, build_detail_content, fill_detail_fields};

/// Opens the raw source URL and copies the record identifiers from the Details
/// header.
pub(super) fn install_detail_link_handlers(ui: &MainWindow) {
    {
        let weak = ui.as_weak();
        ui.on_open_detail_source_url(move |raw_url| {
            let Some(ui) = weak.upgrade() else { return };
            let raw_url = raw_url.to_string();
            let Ok(parsed) = url::Url::parse(&raw_url) else {
                ui.set_status("Source URL is invalid".into());
                return;
            };
            if !matches!(parsed.scheme(), "http" | "https") {
                ui.set_status("Only HTTP and HTTPS source links can be opened".into());
                return;
            }
            if let Err(error) = webbrowser::open(parsed.as_str()) {
                log::warn!("Could not open source URL: {error}");
                ui.set_status("Could not open source URL".into());
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_copy_detail_item_id(move |item_id| {
            let Some(ui) = weak.upgrade() else { return };
            match crate::copy_text_to_clipboard(item_id.as_str()) {
                Ok(()) => {
                    ui.set_detail_id_copied(true);
                    ui.set_toast_message("Item ID copied to clipboard".into());
                    ui.set_toast_type("info".into());
                    ui.set_toast_action_text("".into());
                    ui.set_toast_visible(true);
                }
                Err(error) => {
                    log::warn!("Could not copy item ID: {error}");
                    ui.set_detail_id_copied(false);
                    ui.set_status("Could not copy item ID to clipboard".into());
                }
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_copy_detail_telegram_id(move |tg_id| {
            let Some(ui) = weak.upgrade() else { return };
            match crate::copy_text_to_clipboard(tg_id.as_str()) {
                Ok(()) => {
                    ui.set_detail_telegram_id_copied(true);
                    ui.set_toast_message("Telegram ID copied to clipboard".into());
                    ui.set_toast_type("info".into());
                    ui.set_toast_action_text("".into());
                    ui.set_toast_visible(true);
                }
                Err(error) => {
                    log::warn!("Could not copy Telegram ID: {error}");
                    ui.set_detail_telegram_id_copied(false);
                    ui.set_status("Could not copy Telegram ID to clipboard".into());
                }
            }
        });
    }
}

/// Fills the Details screen from the record, then refreshes artwork and
/// recommendations in the background. Split out of the handler so the
/// registration stays a one-liner.
fn open_item_detail(ui: &MainWindow, ctx: &AppContext, id: String) {
    let weak = ui.as_weak();
    let local_store = ctx.local_store.clone();
    let credential_store = ctx.credential_store.clone();
    let session_ctrl = ctx.session_ctrl.clone();
    let ctx_detail = ctx.clone();
    let Some(ui) = weak.upgrade() else { return };
    let id = id.to_string();
    if ui.get_active_screen() == "browse" {
        ui.invoke_cache_catalog_view();
    }
    // Snapshot the screen being left (player, list, …) before any part
    // of this handler mutates UI state, so Back really returns there.
    ctx_detail.push_nav_destination(crate::handlers::browsing::current_nav_destination(
        &ui,
        &ctx_detail,
    ));

    let Some(target_item) = resolve_detail_target(&ui, &ctx_detail, &id) else {
        return;
    };
    if dispatch_pseudo_item(&ui, &target_item) {
        return;
    }

    let artwork = build_detail_artwork(&target_item, &credential_store);
    let content = build_detail_content(&target_item, &local_store, &session_ctrl);
    fill_detail_fields(&ui, &target_item, &content, &artwork);

    // Warm the Telegram resolve chain while the user reads the details, so
    // the play click does not pay for it. Fire-and-forget; failures are
    // only logged because playback retries the resolve anyway.
    if target_item.is_telegram() {
        spawn_prewarm_stream(&target_item, artwork.session.as_ref());
    }

    // The library size may be missing. Resolve it off the UI thread from
    // trusted sources, keeping "Unavailable" when unknown.
    if target_item.media_size_bytes().is_none() {
        spawn_detail_size_probe(&weak, &target_item, &ctx_detail, artwork.session.as_ref());
    }

    spawn_similar_items_fetch(
        &ui,
        &target_item,
        artwork.session.as_ref(),
        artwork.token.clone(),
        ctx_detail.catalog.similar_catalog.clone(),
    );

    ui.set_detail_visible(false);
    ui.set_active_screen("video-details".into());

    if artwork.cached_backdrop.is_none()
        && let Some(backdrop_url) = artwork.backdrop_url.as_deref()
    {
        spawn_detail_backdrop_fetch(
            &weak,
            &target_item.id,
            backdrop_url,
            artwork.token.as_deref(),
        );
    }

    let needs_artwork_refresh = (!artwork.card.fallback_thumbnail_url.is_empty()
        && target_item.is_telegram())
        || (!artwork.card.has_thumbnail && !artwork.url.is_empty());
    if needs_artwork_refresh {
        spawn_detail_thumbnail_refresh(
            &weak,
            &target_item.id,
            &artwork.card,
            artwork.token.as_deref(),
        );
    }

    if !artwork.performer_image_jobs.is_empty() {
        spawn_detail_performer_images(
            &weak,
            &target_item.id,
            artwork.session.as_ref(),
            artwork.performer_image_jobs.clone(),
        );
    }

    // A corrected title, cast or poster under the same URL has to be visible
    // when the user returns to this screen, without a forced refresh or a cache
    // clear. This re-asks the one record and revalidates its artwork; it never
    // rescans the catalog.
    spawn_detail_refresh(
        &weak,
        &target_item.id,
        &target_item,
        &artwork.url,
        &ctx_detail,
    );
}

/// Asks the resolver to warm the Telegram resolve chain for this video in the
/// background. The endpoint is deduped server-side (repeat calls within the
/// warm TTL are free), so overlapping details opens cost nothing.
fn spawn_prewarm_stream(item: &TvItem, session: Option<&adult_hub_storage::Session>) {
    let Some(session) = session else { return };
    let item_id = item.id.clone();
    let server_url = session.server_url.clone();
    let token = session.access_token.clone();
    std::thread::spawn(move || {
        let Ok(client) = adult_hub_client::AdultHubClient::new(&server_url) else {
            return;
        };
        if let Err(error) = client.with_token(&token).prewarm_playback_stream(&item_id) {
            log::debug!("Playback prewarm for {item_id} skipped: {error}");
        }
    });
}

/// Looks the record up (or synthesizes it from the id) and marks it active.
fn resolve_detail_target(ui: &MainWindow, ctx: &AppContext, id: &str) -> Option<TvItem> {
    let target_item = ctx
        .find_catalog_item(id)
        .or_else(|| crate::handlers::browsing::synthesize_item_from_id(id));
    let Some(item) = target_item else {
        show_error(
            ui,
            "This item is no longer in the current catalog. Refresh and try again.",
        );
        return None;
    };
    *ctx.playback
        .detail_active_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item.clone());
    Some(item)
}

/// Genre, performer and studio pseudo items open their own screen instead of the
/// details view; `true` means this handler is done.
fn dispatch_pseudo_item(ui: &MainWindow, item: &TvItem) -> bool {
    if item.genres.iter().any(|tag| tag == "__adult_hub_genre") {
        ui.set_detail_visible(false);
        ui.set_active_screen("browse".into());
        ui.set_catalog_category_drilldown(true);
        ui.set_active_category("Latest".into());
        ui.set_search_query("".into());
        ui.set_catalog_genre_query(item.title.clone().into());
        ui.invoke_set_catalog_text_filter("genre".into(), item.title.clone().into());
        return true;
    }

    if item.genres.iter().any(|tag| tag == "__adult_hub_performer") {
        let performer_key = if !item.id.is_empty() {
            item.id.clone()
        } else {
            format!("name:{}", item.title)
        };
        ui.invoke_open_performer_profile(performer_key.into());
        return true;
    }
    if item.genres.iter().any(|tag| tag == "__adult_hub_studio") {
        ui.invoke_open_studio_profile(item.title.clone().into());
        return true;
    }
    false
}

/// Opens the Details screen: fills every field from the record.
pub(super) fn install_open_item_detail_handler(ui: &MainWindow, ctx: &AppContext) {
    let weak = ui.as_weak();
    let ctx = ctx.clone();
    ui.on_open_item_detail(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        open_item_detail(&ui, &ctx, id.to_string());
    });
}

/// Closes the Details screen and returns to the screen that opened it.
pub(super) fn install_detail_close_handler(ui: &MainWindow, ctx: &AppContext) {
    {
        let weak = ui.as_weak();
        let player = ctx.player.clone();
        let ctx_close = ctx.clone();
        ui.on_close_item_detail(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_detail_visible(false);
                if ui.get_active_screen() == "video-details" {
                    ui.invoke_navigate_back();
                    return;
                }
                if ui.get_active_screen() == "player" {
                    let was_playing = ctx_close
                        .playback
                        .player_paused_for_details
                        .swap(false, std::sync::atomic::Ordering::SeqCst);
                    if was_playing {
                        if let Some(p) = &player {
                            let _ = p.set_pause(false);
                        }
                        ui.set_playing(true);
                    }
                }
            }
        });
    }
}
