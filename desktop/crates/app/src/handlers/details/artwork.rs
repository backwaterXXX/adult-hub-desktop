//! Background artwork, size and thumbnail work for the detail screen.

use crate::MainWindow;
use crate::VideoCardData;
use crate::context::AppContext;
use adult_hub_client::TvItem;

use super::media_probe::resolve_real_media_size;
use super::render::{build_detail_artwork, build_detail_content, fill_detail_fields};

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
        let Ok(artwork) = crate::thumbnails::fetch_and_cache_artwork_revalidated(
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

/// Merges a freshly fetched catalog record into the item the Details screen is
/// showing: corrected titles, cast and artwork come from the server, while the
/// playback facts learned in this session (position, played state, favourite)
/// stay local, because the detail response knows nothing about them.
pub(crate) fn merge_detail_refresh(current: &TvItem, fresh: TvItem) -> TvItem {
    TvItem {
        playback_position_ticks: current.playback_position_ticks,
        played_percentage: current.played_percentage,
        is_played: current.is_played,
        is_favorite: current.is_favorite,
        // A response without a runtime must not erase a known duration.
        runtime_ticks: fresh.runtime_ticks.or(current.runtime_ticks),
        ..fresh
    }
}

/// Whether a refresh actually changed something, so an unchanged record costs no
/// UI work.
fn detail_refresh_changed(current: &TvItem, merged: &TvItem) -> bool {
    current.title != merged.title
        || current.overview != merged.overview
        || current.year != merged.year
        || current.primary_image_tag != merged.primary_image_tag
        || current.backdrop_image_tag != merged.backdrop_image_tag
        || current.genres != merged.genres
        || current.tags != merged.tags
        || current.studios != merged.studios
        || current.people.len() != merged.people.len()
        || current
            .people
            .iter()
            .zip(merged.people.iter())
            .any(|(a, b)| a.name != b.name)
}

/// Refreshes what the Details screen shows when the user returns to it: the
/// record (a corrected spelling, cast or artwork must appear without clearing a
/// cache) and the poster under the same URL through an age/ETag check. No
/// catalog scan and no list rebuild happen here.
pub(super) fn spawn_detail_refresh(
    weak: &slint::Weak<MainWindow>,
    item_id: &str,
    current: &TvItem,
    poster_url: &str,
    ctx: &AppContext,
) {
    let Some(session) = ctx.credential_store.get().ok().flatten() else {
        return;
    };
    let weak = weak.clone();
    let item_id = item_id.to_string();
    let current = current.clone();
    let poster_url = poster_url.to_string();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let refreshed = adult_hub_client::AdultHubClient::new(&session.server_url)
            .map(|client| client.with_token(session.access_token.clone()))
            .ok()
            .and_then(|client| match client.get_catalog_video_detail(&item_id) {
                Ok(detail) => {
                    let merged = merge_detail_refresh(&current, TvItem::from(detail));
                    detail_refresh_changed(&current, &merged).then_some(merged)
                }
                Err(error) => {
                    log::debug!("Detail refresh for {item_id} skipped: {error}");
                    None
                }
            });

        let revalidated = if poster_url.is_empty() {
            None
        } else {
            crate::thumbnails::fetch_and_cache_artwork_revalidated(
                &poster_url,
                Some(&session.access_token),
                crate::thumbnails::DETAIL_ARTWORK_WIDTH,
            )
            .ok()
        };

        if refreshed.is_none() && revalidated.is_none() {
            return;
        }

        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_detail_id() != item_id.as_str() {
                return;
            }
            if let Some(item) = refreshed {
                let artwork = build_detail_artwork(&item, &ctx.credential_store);
                let content = build_detail_content(&item, &ctx.local_store, &ctx.session_ctrl);
                fill_detail_fields(&ui, &item, &content, &artwork);
                // Keep the record the next Details open reads in step with what
                // is on screen now.
                *ctx.playback
                    .detail_active_item
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item);
            }
            if let Some(artwork) = revalidated
                && !artwork.poor
            {
                let image = crate::thumbnails::remember_artwork_image(
                    &poster_url,
                    crate::thumbnails::DETAIL_ARTWORK_WIDTH,
                    &artwork,
                );
                ui.set_detail_thumbnail(image);
                ui.set_detail_has_thumbnail(true);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, runtime_ticks: Option<i64>) -> TvItem {
        TvItem {
            id: "telegram:-100:1:1".into(),
            title: title.into(),
            overview: None,
            year: None,
            runtime_ticks,
            genres: vec!["Drama".into()],
            tags: vec![],
            studios: vec![],
            people: vec![],
            primary_image_tag: Some("poster-a".into()),
            backdrop_image_tag: None,
            thumb_image_tag: None,
            child_count: None,
            is_favorite: false,
            playback_position_ticks: 0,
            played_percentage: None,
            is_played: false,
            provider_video_id: Some("-100:1:1".into()),
            source_provider: None,
            media_source_id: None,
            container: None,
            file_size_bytes: None,
            width: None,
            height: None,
            community_rating: None,
        }
    }

    #[test]
    fn a_refresh_takes_the_servers_corrections_and_keeps_local_playback_state() {
        let mut current = item("Wrong spelling", Some(10_000_000));
        current.playback_position_ticks = 42_000_000;
        current.played_percentage = Some(70.0);
        current.is_favorite = true;

        let mut fresh = item("Corrected spelling", Some(10_000_000));
        fresh.primary_image_tag = Some("poster-b".into());

        let merged = merge_detail_refresh(&current, fresh);

        assert_eq!(merged.title, "Corrected spelling");
        assert_eq!(merged.primary_image_tag.as_deref(), Some("poster-b"));
        assert_eq!(
            merged.playback_position_ticks, 42_000_000,
            "the position reached here is not the server's to overwrite"
        );
        assert_eq!(merged.played_percentage, Some(70.0));
        assert!(merged.is_favorite);
    }

    #[test]
    fn a_response_without_a_runtime_does_not_erase_the_known_duration() {
        let current = item("A film", Some(10_000_000));
        let merged = merge_detail_refresh(&current, item("A film", None));
        assert_eq!(merged.runtime_ticks, Some(10_000_000));
    }

    #[test]
    fn an_unchanged_record_costs_no_ui_work() {
        let current = item("A film", Some(10_000_000));
        let merged = merge_detail_refresh(&current, item("A film", Some(10_000_000)));
        assert!(!detail_refresh_changed(&current, &merged));

        let merged_with_new_title =
            merge_detail_refresh(&current, item("New title", Some(10_000_000)));
        assert!(detail_refresh_changed(&current, &merged_with_new_title));
    }
}
