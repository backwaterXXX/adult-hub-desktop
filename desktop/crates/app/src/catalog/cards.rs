//! Card construction: the field mapping from catalog items to grid cards.
use crate::VideoCardData;
use adult_hub_client::TvItem;

use super::title::display_title;

pub fn tv_item_to_card(item: &TvItem) -> VideoCardData {
    let year_str = item.year.map(|y| y.to_string()).unwrap_or_default();
    let duration_str = item.formatted_duration();
    let provider = card_provider_kind(item);
    let progress = card_progress(item);
    let artwork = card_artwork(item);

    VideoCardData {
        id: item.id.clone().into(),
        title: display_title(item).into(),
        genre: item
            .genres
            .iter()
            .find(|genre| !genre.starts_with("__adult_hub_"))
            .map(|genre| genre.to_uppercase())
            .unwrap_or_default()
            .into(),
        duration: duration_str.into(),
        year: year_str.into(),
        is_played: progress.is_played,
        provider: provider.into(),
        is_favorite: item.is_favorite,
        studio: card_studio_subtitle(item).into(),
        progress: progress.value.clamp(0.0, 1.0),
        has_thumbnail: artwork.has_thumbnail,
        thumbnail_state: card_thumbnail_state(&artwork).into(),
        thumbnail: artwork.thumbnail,
        card_index: 0,
        thumbnail_url: artwork.thumbnail_url.into(),
        fallback_thumbnail_url: artwork.fallback_thumbnail_url.into(),
        alternate_thumbnail_url: "".into(),
    }
}

/// Provider kind the card shows, from the taxonomy tags, the source or the id.
fn card_provider_kind(item: &TvItem) -> String {
    if item.is_telegram() {
        "telegram".to_string()
    } else if item.genres.iter().any(|tag| tag == "__adult_hub_performer") {
        "performer".to_string()
    } else if item.genres.iter().any(|tag| tag == "__adult_hub_studio") {
        "studio".to_string()
    } else if item.genres.iter().any(|tag| tag == "__adult_hub_genre") {
        "genre".to_string()
    } else if let Some(provider) = item.source_provider.as_deref() {
        provider.to_ascii_lowercase()
    } else if item.id == "sample"
        || item.id == "sample2"
        || item.id.starts_with('/')
        || item.id.contains(":\\")
    {
        "local".to_string()
    } else {
        "adult_hub".to_string()
    }
}

/// Studio row of the card: the hub count for taxonomy cards, the studio otherwise.
fn card_studio_subtitle(item: &TvItem) -> String {
    if item.genres.iter().any(|tag| {
        tag == "__adult_hub_performer" || tag == "__adult_hub_studio" || tag == "__adult_hub_genre"
    }) {
        // The hub name is identical on every taxonomy card, so only the
        // item count carries information.
        match item.child_count.filter(|count| *count > 0) {
            Some(1) => "1 movie".to_string(),
            Some(count) => format!("{count} movies"),
            None => String::new(),
        }
    } else {
        item.studios.first().cloned().unwrap_or_default()
    }
}

/// Progress fraction and finished flag a card shows.
struct CardProgress {
    value: f32,
    is_played: bool,
}

fn card_progress(item: &TvItem) -> CardProgress {
    // Video progress must be computed from actual playback position & duration:
    // Do NOT let the watched/played flag automatically force 100% completed if the item
    // currently has a valid partial resume position (e.g. 2:21 into a 10m video).
    let (value, is_played) = if item.playback_position_ticks > 0
        && item.runtime_ticks.unwrap_or(0) > 0
    {
        let fraction = (item.playback_position_ticks as f32) / (item.runtime_ticks.unwrap() as f32);
        let clamped = fraction.clamp(0.0, 1.0);
        if clamped >= 0.90 {
            (1.0, true)
        } else {
            (clamped, false)
        }
    } else if let Some(pct) = item.played_percentage {
        let fraction = (pct as f32 / 100.0).clamp(0.0, 1.0);
        if fraction >= 0.90 {
            (1.0, true)
        } else if fraction > 0.0 {
            (fraction, false)
        } else {
            (0.0, item.is_played)
        }
    } else if item.is_played {
        (1.0, true)
    } else {
        (0.0, false)
    };
    CardProgress { value, is_played }
}

/// Artwork a card can show right away, without decoding anything.
struct CardArtwork {
    thumbnail_url: String,
    fallback_thumbnail_url: String,
    has_thumbnail: bool,
    thumbnail: slint::Image,
}

fn card_artwork(item: &TvItem) -> CardArtwork {
    let thumbnail_url = if item.source_provider.is_some() {
        item.primary_image_tag
            .as_deref()
            .and_then(crate::thumbnails::resolve_resolver_thumbnail_url)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let fallback_thumbnail_url = if item.is_telegram() {
        crate::thumbnails::phash_thumbnail_url(&item.id).unwrap_or_default()
    } else {
        String::new()
    };
    // Cache entries are keyed by the actual source URL. Falling back to the
    // item ID can reuse an image cached by an older mapping even when this
    // record currently has no matching artwork source.
    let cache_key = if !thumbnail_url.is_empty() {
        Some(thumbnail_url.as_str())
    } else if !fallback_thumbnail_url.is_empty() {
        Some(fallback_thumbnail_url.as_str())
    } else {
        None
    };
    // Never decode artwork here: card builders run inside UI callbacks. Only an
    // image decoded earlier by the worker pipeline is attached immediately;
    // everything else shows the placeholder until the batch arrives.
    let (has_thumbnail, thumbnail) = if let Some(cache_key) = cache_key {
        if let Some(img) =
            crate::thumbnails::cached_memory_image(cache_key, crate::thumbnails::CARD_ARTWORK_WIDTH)
        {
            (true, img)
        } else {
            (false, slint::Image::default())
        }
    } else {
        (false, slint::Image::default())
    };
    CardArtwork {
        thumbnail_url,
        fallback_thumbnail_url,
        has_thumbnail,
        thumbnail,
    }
}

/// Coarse artwork state the card's placeholder row keys off.
fn card_thumbnail_state(artwork: &CardArtwork) -> &'static str {
    if artwork.has_thumbnail {
        "ready"
    } else if !artwork.thumbnail_url.is_empty() || !artwork.fallback_thumbnail_url.is_empty() {
        "loading"
    } else {
        "missing"
    }
}

pub fn tv_item_to_card_for_server(item: &TvItem, server_url: &str) -> VideoCardData {
    let mut card = tv_item_to_card(item);
    let (image_url, fallback_image_url, alternate_image_url): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = if item.source_provider.is_some()
        || item.primary_image_tag.as_deref().is_some_and(|t| {
            let trimmed = t.trim();
            !trimmed.starts_with("//")
                && (trimmed.starts_with('/')
                    || trimmed.starts_with("http://")
                    || trimmed.starts_with("https://"))
        }) {
        (
            item.primary_image_tag
                .as_deref()
                .and_then(crate::thumbnails::resolve_resolver_thumbnail_url)
                .or_else(|| {
                    let tag = item.primary_image_tag.as_deref()?.trim();
                    if tag.is_empty() || tag.starts_with("//") {
                        return None;
                    }
                    let base = url::Url::parse(server_url).ok()?;
                    if !matches!(base.scheme(), "http" | "https") {
                        return None;
                    }
                    if tag.starts_with("http://") || tag.starts_with("https://") {
                        let parsed_tag = url::Url::parse(tag).ok()?;
                        if parsed_tag.origin() == base.origin() {
                            Some(parsed_tag.to_string())
                        } else {
                            None
                        }
                    } else {
                        let base_path = base.path().trim_end_matches('/');
                        let rel_path = tag.trim_start_matches('/');
                        let mut resolved_url = base.clone();
                        let full_path = if base_path.is_empty() {
                            format!("/{rel_path}")
                        } else {
                            format!("{base_path}/{rel_path}")
                        };
                        resolved_url.set_path(&full_path);
                        Some(resolved_url.to_string())
                    }
                }),
            None,
            None,
        )
    } else {
        (None, None, None)
    };

    if let Some(url) = image_url {
        card.thumbnail_url = url.clone().into();
        if item.source_provider.is_none() {
            card.fallback_thumbnail_url = fallback_image_url.unwrap_or_default().into();
            card.alternate_thumbnail_url = alternate_image_url.unwrap_or_default().into();
        }
        if let Some(image) =
            crate::thumbnails::cached_memory_image(&url, crate::thumbnails::CARD_ARTWORK_WIDTH)
        {
            card.has_thumbnail = true;
            card.thumbnail_state = "ready".into();
            card.thumbnail = image;
        } else {
            card.thumbnail_state = "loading".into();
        }
    }
    card
}
