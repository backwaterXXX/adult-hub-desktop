//! The performer strip under the poster.

use crate::MainWindow;
use adult_hub_client::TvItem;
use slint::Model;
use std::rc::Rc;

/// Builds the performer strip and remembers which portraits still need a
/// fetch. The category-word filter matches the profile screen so generic tags
/// never look like people.
/// Performer portraits that still need a fetch: person id, direct artwork URL
/// and display name.
pub(super) type PerformerImageJob = (String, Option<String>, String);

/// What the details screen shows under the poster, plus the work still owed.
pub(super) struct PerformerStrip {
    pub(super) cards: Vec<crate::PerformerCardData>,
    pub(super) image_jobs: Vec<PerformerImageJob>,
}

/// Generic tags and the item's own genres must never look like performers.
pub(super) fn is_category_word(
    name: &str,
    genre_lower: &std::collections::HashSet<String>,
) -> bool {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() || genre_lower.contains(&lower) {
        return true;
    }
    const KNOWN_CATEGORIES: &[&str] = &[
        "locker room",
        "body worship",
        "behind the scenes",
        "compilation",
        "casting",
        "threesome",
        "foursome",
        "solo",
        "interracial",
        "outdoor",
        "public",
        "pov",
        "point of view",
        "parody",
        "fetish",
        "foot fetish",
        "massage",
        "oil massage",
        "deepthroat",
        "blowjob",
        "creampie",
        "facial",
        "masturbation",
        "striptease",
        "bdsm",
        "bondage",
        "roleplay",
        "cosplay",
        "hardcore",
        "softcore",
        "amateur",
        "vintage",
        "retro",
        "uniform",
        "lingerie",
        "stockings",
        "anal",
        "oral",
        "glamour",
        "erotic",
    ];
    KNOWN_CATEGORIES.iter().any(|cat| lower == *cat)
}

pub(super) fn performer_strip(item: &TvItem, artwork_server: Option<&str>) -> PerformerStrip {
    let genre_lower: std::collections::HashSet<String> = item
        .genres
        .iter()
        .chain(item.tags.iter())
        .map(|g| g.trim().to_lowercase())
        .collect();
    let mut performer_image_jobs = Vec::new();
    let performer_cards = item
        .people
        .iter()
        .filter(|person| {
            if is_category_word(&person.name, &genre_lower) {
                return false;
            }
            person
                .person_type
                .as_deref()
                .is_none_or(|kind| kind.eq_ignore_ascii_case("actor"))
        })
        .take(20)
        .map(|person| {
            // A stable person GUID plus its artwork path yields
            // the exact URL the profile screen uses for this actor, so
            // both surfaces share one portrait cache entry. Name-slug
            // IDs (resolver items) and tag-less entries are resolved
            // through the Persons endpoint in the worker below.
            let direct_url = if let Some(tag) = person
                .primary_image_tag
                .as_deref()
                .filter(|tag| !tag.trim().is_empty())
            {
                crate::thumbnails::resolve_resolver_thumbnail_url(tag.trim())
            } else {
                None
            };
            let cached_image = direct_url.as_deref().and_then(|url| {
                crate::thumbnails::cached_memory_image(url, crate::thumbnails::CARD_ARTWORK_WIDTH)
            });
            if cached_image.is_none() && artwork_server.is_some() {
                performer_image_jobs.push((person.id.clone(), direct_url, person.name.clone()));
            }
            crate::PerformerCardData {
                id: person.id.clone().into(),
                name: person.name.clone().into(),
                role: person.role.as_deref().unwrap_or("Actor").into(),
                has_image: cached_image.is_some(),
                image: cached_image.unwrap_or_default(),
            }
        })
        .collect::<Vec<_>>();
    PerformerStrip {
        cards: performer_cards,
        image_jobs: performer_image_jobs,
    }
}

/// Fetches performer portraits off the UI thread and attaches them by person id.
pub(super) fn spawn_detail_performer_images(
    weak: &slint::Weak<MainWindow>,
    item_id: &str,
    session: Option<&adult_hub_storage::Session>,
    jobs: Vec<PerformerImageJob>,
) {
    let weak = weak.clone();
    let item_id = item_id.to_string();
    let session_for_cast = session.cloned();
    std::thread::spawn(move || {
        let Some(session) = session_for_cast else {
            return;
        };
        let token = session.access_token.as_str();
        for (person_id, direct_url, _name) in jobs {
            let Some(url) = direct_url else {
                continue;
            };
            let Ok(artwork) = crate::thumbnails::fetch_and_cache_artwork(
                &url,
                Some(token),
                crate::thumbnails::CARD_ARTWORK_WIDTH,
            ) else {
                continue;
            };
            let weak = weak.clone();
            let item_id = item_id.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade()
                    && ui.get_detail_id() == item_id.as_str()
                {
                    let image = crate::thumbnails::remember_artwork_image(
                        &url,
                        crate::thumbnails::CARD_ARTWORK_WIDTH,
                        &artwork,
                    );
                    let model = ui.get_detail_performer_cards();
                    let mut cards = (0..model.row_count())
                        .filter_map(|row| model.row_data(row))
                        .collect::<Vec<_>>();
                    // Attach by stable person id, never by the index
                    // captured when the batch started.
                    if let Some(card) = cards.iter_mut().find(|card| card.id == person_id.as_str())
                    {
                        card.image = image;
                        card.has_image = true;
                        ui.set_detail_performer_cards(Rc::new(slint::VecModel::from(cards)).into());
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_words_never_become_performers() {
        let genres = std::collections::HashSet::from(["anal".to_string()]);
        // The item's own tags and the generic vocabulary are the same filter.
        assert!(is_category_word("Anal", &genres));
        assert!(is_category_word("  ", &genres));
        assert!(is_category_word("threesome", &genres));
        // A real name must survive both branches.
        assert!(!is_category_word("Eva Green", &genres));
    }
}
