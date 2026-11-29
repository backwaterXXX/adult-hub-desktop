//! Background artwork, size and thumbnail work for the detail screen.

use crate::MainWindow;
use crate::VideoCardData;
use crate::context::AppContext;
use adult_hub_client::TvItem;

use super::media_probe::resolve_real_media_size;

/// Resolves the real media size off the UI thread, so the size field can replace
/// "Unavailable" once the trusted source answers.
pub(super) fn spawn_detail_size_probe(
    weak: &slint::Weak<MainWindow>,
    item: &TvItem,
    ctx: &AppContext,
    session: Option<&adult_hub_storage::Session>,
) {
    let weak = weak.clone();
    let item_id = item.id.clone();
    let item_for_size = item.clone();
    let session_for_size = session.cloned();
    let ctx_for_size = ctx.clone();
    std::thread::spawn(move || {
        let Some(bytes) =
            resolve_real_media_size(&item_for_size, &ctx_for_size, session_for_size.as_ref())
        else {
            return;
        };
        let text = adult_hub_player::format_file_size(bytes);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade()
                && ui.get_detail_id() == item_id.as_str()
            {
                ui.set_detail_file_size(text.into());
            }
        });
    });
}

/// Fetches the backdrop off the UI thread when only the record's URL is known.
pub(super) fn spawn_detail_backdrop_fetch(
    weak: &slint::Weak<MainWindow>,
    item_id: &str,
    backdrop_url: &str,
    token: Option<&str>,
) {
    let weak = weak.clone();
    let item_id = item_id.to_string();
    let backdrop_url = backdrop_url.to_string();
    let token = token.map(str::to_string);
    std::thread::spawn(move || {
        let Ok(artwork) = crate::thumbnails::fetch_and_cache_artwork(
            &backdrop_url,
            token.as_deref(),
            crate::thumbnails::DETAIL_ARTWORK_WIDTH,
        ) else {
            return;
        };
        // Reject empty/black artwork just like Android TV. The
        // detail poster remains visible underneath as the fallback.
        if artwork.poor {
            return;
        }
        let backdrop_url = backdrop_url.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade()
                && ui.get_detail_id() == item_id.as_str()
            {
                let image = crate::thumbnails::remember_artwork_image(
                    &backdrop_url,
                    crate::thumbnails::DETAIL_ARTWORK_WIDTH,
                    &artwork,
                );
                ui.set_detail_backdrop(image);
                ui.set_detail_has_backdrop(true);
            }
        });
    });
}

/// Re-fetches the poster when the record only carries a placeholder or referral.
pub(super) fn spawn_detail_thumbnail_refresh(
    weak: &slint::Weak<MainWindow>,
    item_id: &str,
    card: &VideoCardData,
    token: Option<&str>,
) {
    let weak = weak.clone();
    let item_id = item_id.to_string();
    let token = token.map(str::to_string);
    let thumbnail_request = crate::catalog::ThumbnailRequest::from(card);
    std::thread::spawn(move || {
        let Some(thumbnail) = crate::catalog::fetch_card_thumbnail_sized(
            &thumbnail_request,
            token.as_deref(),
            crate::thumbnails::DETAIL_ARTWORK_WIDTH,
        ) else {
            return;
        };
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade()
                && ui.get_detail_id() == item_id.as_str()
            {
                let image = crate::thumbnails::remember_artwork_image(
                    &thumbnail.url,
                    crate::thumbnails::DETAIL_ARTWORK_WIDTH,
                    &thumbnail.artwork,
                );
                ui.set_detail_thumbnail(image);
                ui.set_detail_has_thumbnail(true);
            }
        });
    });
}
