//! "Similar titles" shelves.

use crate::MainWindow;
use crate::VideoCardData;
use crate::catalog::tv_item_to_card;
use crate::catalog::tv_item_to_card_for_server;
use adult_hub_client::TvItem;
use slint::ComponentHandle;
use slint::Model;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;

/// Loads backend recommendations off the UI thread.
pub(super) fn spawn_similar_items_fetch(
    ui: &MainWindow,
    target_item: &TvItem,
    session: Option<&adult_hub_storage::Session>,
    token: Option<String>,
    similar_catalog: Arc<Mutex<Vec<TvItem>>>,
) {
    ui.set_detail_similar_items(Rc::new(slint::VecModel::from(Vec::<VideoCardData>::new())).into());
    ui.set_detail_similar_reasons(
        Rc::new(slint::VecModel::from(Vec::<slint::SharedString>::new())).into(),
    );
    ui.set_detail_similar_loading(true);
    let detail_id = target_item.id.clone();
    let session_for_similar = session.cloned();
    let weak_for_similar = ui.as_weak();
    let catalog_for_similar = similar_catalog;
    let artwork_token_for_similar = token;
    std::thread::spawn(move || {
        // Reasons are kept before the items are flattened to `TvItem`, because
        // that model has no field for them. A missing reason stays `None`: the
        // shelf then shows no explanation for that card.
        let (similar_items, similar_reasons) = match session_for_similar.as_ref() {
            Some(session) => match adult_hub_client::AdultHubClient::new(&session.server_url) {
                Ok(client) => {
                    let client = client.with_token(&session.access_token);
                    match client.get_similar_videos(&detail_id, 8) {
                        Ok(response) => {
                            let reasons = response
                                .items
                                .iter()
                                .map(|item| {
                                    item.primary_reason()
                                        .map(slint::SharedString::from)
                                        .unwrap_or_default()
                                })
                                .collect::<Vec<_>>();
                            (
                                response.items.into_iter().map(TvItem::from).collect(),
                                reasons,
                            )
                        }
                        Err(error) => {
                            log::warn!("Similar videos request failed: {error}");
                            (Vec::new(), Vec::new())
                        }
                    }
                }
                Err(error) => {
                    log::warn!("Similar videos client failed: {error}");
                    (Vec::new(), Vec::new())
                }
            },
            None => (Vec::new(), Vec::new()),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak_for_similar.upgrade() else {
                return;
            };
            if ui.get_detail_id() != detail_id.as_str() {
                return;
            }
            *catalog_for_similar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = similar_items.clone();
            let weak = weak_for_similar;
            let artwork_session = session_for_similar;
            let artwork_token = artwork_token_for_similar;
            let similar_cards: Vec<VideoCardData> = similar_items
                .into_iter()
                .map(|item| {
                    if let Some(session) = &artwork_session {
                        tv_item_to_card_for_server(&item, &session.server_url)
                    } else {
                        tv_item_to_card(&item)
                    }
                })
                .collect();
            let initial_sim_image_jobs: Vec<(String, crate::catalog::ThumbnailRequest)> =
                similar_cards
                    .iter()
                    .filter(|card| {
                        !card.has_thumbnail
                            || (card.provider == "telegram"
                                && !card.fallback_thumbnail_url.is_empty())
                    })
                    .map(|card| {
                        (
                            card.id.to_string(),
                            crate::catalog::ThumbnailRequest::from(card),
                        )
                    })
                    .collect();
            let sim_model = Rc::new(slint::VecModel::from(similar_cards));
            ui.set_detail_similar_items(sim_model.into());
            // Published alongside the cards, so the caption index always matches
            // the card index. An empty reason list is valid.
            ui.set_detail_similar_reasons(Rc::new(slint::VecModel::from(similar_reasons)).into());
            ui.set_detail_similar_loading(false);

            if !initial_sim_image_jobs.is_empty() {
                let weak = weak.clone();
                let detail_id = detail_id.clone();
                let token = artwork_token.clone();
                std::thread::spawn(move || {
                    for (card_id, request) in initial_sim_image_jobs {
                        let Some(thumbnail) =
                            crate::catalog::fetch_card_thumbnail(&request, token.as_deref())
                        else {
                            continue;
                        };
                        let weak = weak.clone();
                        let detail_id = detail_id.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade()
                                && ui.get_detail_id() == detail_id.as_str()
                            {
                                let image = crate::thumbnails::remember_artwork_image(
                                    &thumbnail.url,
                                    crate::thumbnails::CARD_ARTWORK_WIDTH,
                                    &thumbnail.artwork,
                                );
                                let model = ui.get_detail_similar_items();
                                let mut cards = (0..model.row_count())
                                    .filter_map(|row| model.row_data(row))
                                    .collect::<Vec<_>>();
                                // Attach by stable record id, never by the index
                                // captured when the batch started.
                                if let Some(card) =
                                    cards.iter_mut().find(|card| card.id == card_id.as_str())
                                {
                                    card.thumbnail = image;
                                    card.thumbnail_url = thumbnail.url.into();
                                    card.has_thumbnail = true;
                                    card.thumbnail_state = "ready".into();
                                    ui.set_detail_similar_items(
                                        Rc::new(slint::VecModel::from(cards)).into(),
                                    );
                                }
                            }
                        });
                    }
                });
            }
        });
    });
}
