//! Turning a `TvItem` into the detail screen fields.

use crate::MainWindow;
use crate::VideoCardData;
use crate::catalog::tv_item_to_card;
use crate::catalog::tv_item_to_card_for_server;
use crate::playback::format_time;
use crate::session::PlaybackSessionController;
use adult_hub_client::TvItem;
use std::rc::Rc;

use super::overview::{ParsedOverview, parse_overview_metadata, resolve_item_telegram_id};
use super::performers::{PerformerImageJob, PerformerStrip, is_category_word, performer_strip};

/// Text and flag fields the details screen shows for one item.
pub(super) struct DetailContent {
    telegram_id: String,
    original_title: String,
    channel: String,
    source_url: String,
    overview: String,
    year: String,
    duration: String,
    studio: String,
    genres: String,
    genre_items: Vec<slint::SharedString>,
    tag_items: Vec<slint::SharedString>,
    resolution: String,
    file_size: String,
    provider: String,
    can_resume: bool,
    resume_text: String,
    performers: Vec<slint::SharedString>,
}

/// Artwork a details open needs, plus the performer portraits still owed.
pub(super) struct DetailArtwork {
    pub(super) session: Option<adult_hub_storage::Session>,
    pub(super) card: VideoCardData,
    pub(super) url: String,
    pub(super) token: Option<String>,
    pub(super) backdrop_url: Option<String>,
    pub(super) cached_backdrop: Option<slint::Image>,
    pub(super) performer_cards: Vec<crate::PerformerCardData>,
    pub(super) performer_image_jobs: Vec<PerformerImageJob>,
}

/// Whether the details screen offers "resume", and the position it resumes at.
pub(super) struct ResumeHint {
    can_resume: bool,
    text: String,
}

/// Reads every text/flag field the details screen shows for one item.
pub(super) fn build_detail_content(
    item: &TvItem,
    local_store: &adult_hub_storage::LocalStore,
    session_ctrl: &PlaybackSessionController,
) -> DetailContent {
    let year_str = item.year.map(|y| y.to_string()).unwrap_or_default();
    let duration_str = item.formatted_duration();
    let resolution_str = match (item.width, item.height) {
        (Some(w), Some(h)) => format!("{w}x{h}"),
        _ => String::new(),
    };
    let studio_str = item.studios.first().cloned().unwrap_or_default();
    let genres_str = item.genres.join(", ");
    let raw_overview = item.overview.clone().unwrap_or_default();
    let clean_title = item.title.trim();
    let disp_title_str = crate::catalog::display_title(item);
    let disp_title = disp_title_str.trim();
    let ParsedOverview {
        clean_overview: overview_str,
        channel: extracted_channel,
        source_url: extracted_source_url,
        telegram_id: extracted_telegram_id,
    } = parse_overview_metadata(&raw_overview, clean_title, disp_title);

    let original_title_str = if clean_title.eq_ignore_ascii_case(disp_title) {
        String::new()
    } else {
        item.title.clone()
    };

    let ResumeHint {
        can_resume,
        text: resume_text,
    } = resolve_resume_hint(local_store, session_ctrl, item);

    let genre_lower: std::collections::HashSet<String> = item
        .genres
        .iter()
        .chain(item.tags.iter())
        .map(|g| g.trim().to_lowercase())
        .collect();

    let performers = item
        .people
        .iter()
        .filter(|p| !is_category_word(&p.name, &genre_lower))
        .map(|p| p.name.clone().into())
        .collect::<Vec<slint::SharedString>>();
    let genre_items = item
        .genres
        .iter()
        .cloned()
        .map(Into::into)
        .collect::<Vec<slint::SharedString>>();

    let tag_items = collect_detail_tags(item);
    let size_str = item.format_media_size();

    let provider_str = item.source_provider.clone().unwrap_or_else(|| {
        if item.is_telegram() {
            "Telegram".to_string()
        } else {
            "Adult Hub".to_string()
        }
    });

    let telegram_id_str = resolve_item_telegram_id(
        item,
        (!extracted_telegram_id.is_empty()).then_some(&extracted_telegram_id),
    )
    .unwrap_or_default();

    DetailContent {
        telegram_id: telegram_id_str,
        original_title: original_title_str,
        channel: extracted_channel,
        source_url: extracted_source_url,
        overview: overview_str,
        year: year_str,
        duration: duration_str,
        studio: studio_str,
        genres: genres_str,
        genre_items,
        tag_items,
        resolution: resolution_str,
        file_size: size_str,
        provider: provider_str,
        can_resume,
        resume_text,
        performers,
    }
}

/// Resolves the poster, backdrop and performer portraits for one item.
pub(super) fn build_detail_artwork(
    item: &TvItem,
    credential_store: &adult_hub_storage::CredentialStore,
) -> DetailArtwork {
    let artwork_session = credential_store.get().ok().flatten();
    let detail_card = artwork_session.as_ref().map_or_else(
        || tv_item_to_card(item),
        |session| tv_item_to_card_for_server(item, &session.server_url),
    );
    let artwork_url = detail_card.thumbnail_url.to_string();
    let backdrop_url = if let Some(tag) = item
        .backdrop_image_tag
        .as_deref()
        .filter(|t| !t.trim().is_empty())
    {
        crate::thumbnails::resolve_resolver_thumbnail_url(tag.trim())
    } else {
        None
    };
    let cached_backdrop = backdrop_url.as_deref().and_then(|url| {
        crate::thumbnails::cached_memory_image(url, crate::thumbnails::DETAIL_ARTWORK_WIDTH)
    });
    let artwork_token = artwork_session
        .as_ref()
        .map(|session| session.access_token.clone());

    let PerformerStrip {
        cards: performer_cards,
        image_jobs: performer_image_jobs,
    } = performer_strip(
        item,
        artwork_session
            .as_ref()
            .map(|session| session.server_url.as_str()),
    );

    DetailArtwork {
        session: artwork_session,
        card: detail_card,
        url: artwork_url,
        token: artwork_token,
        backdrop_url,
        cached_backdrop,
        performer_cards,
        performer_image_jobs,
    }
}

/// Resolves the resume position and whether it is worth offering.
fn resolve_resume_hint(
    local_store: &adult_hub_storage::LocalStore,
    session_ctrl: &PlaybackSessionController,
    item: &TvItem,
) -> ResumeHint {
    let duration_ms = item.runtime_ticks.map(|t| (t / 10_000) as u64).unwrap_or(0);
    let resume_ms =
        PlaybackSessionController::resolve_item_resume_position(local_store, session_ctrl, item);

    let can_resume = resume_ms
        .is_some_and(|ms| PlaybackSessionController::should_prompt_resume(ms, duration_ms));
    let text = if can_resume {
        format_time(resume_ms.unwrap_or(0) as f64 / 1000.0)
    } else {
        String::new()
    };
    ResumeHint { can_resume, text }
}

/// Item, title and overview tags, de-duplicated by name.
fn collect_detail_tags(item: &TvItem) -> Vec<slint::SharedString> {
    let mut combined_tags: Vec<String> = Vec::new();
    let mut add_tag = |raw_tag: &str| {
        let cleaned = raw_tag.trim().trim_start_matches('#').trim();
        if !cleaned.is_empty()
            && !combined_tags
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(cleaned))
        {
            combined_tags.push(cleaned.to_string());
        }
    };

    for t in &item.tags {
        add_tag(t);
    }
    let (_, extracted_tags) = crate::catalog::extract_title_tags_and_clean_title(&item.title);
    for t in extracted_tags {
        add_tag(&t);
    }
    if let Some(overview) = item.overview.as_deref() {
        let (_, overview_tags) = crate::catalog::extract_title_tags_and_clean_title(overview);
        for t in overview_tags {
            add_tag(&t);
        }
    }
    combined_tags.into_iter().map(Into::into).collect()
}

/// Fills every details field, in the order the screen expects them.
pub(super) fn fill_detail_fields(
    ui: &MainWindow,
    item: &TvItem,
    content: &DetailContent,
    artwork: &DetailArtwork,
) {
    ui.set_detail_id(item.id.clone().into());
    ui.set_detail_telegram_id(content.telegram_id.clone().into());
    ui.set_detail_title(crate::catalog::display_title(item).into());
    ui.set_detail_original_title(content.original_title.clone().into());
    ui.set_detail_channel(content.channel.clone().into());
    ui.set_detail_source_url(content.source_url.clone().into());
    ui.set_detail_id_copied(false);
    ui.set_detail_telegram_id_copied(false);
    ui.set_detail_overview(content.overview.clone().into());
    ui.set_detail_year(content.year.clone().into());
    ui.set_detail_duration(content.duration.clone().into());
    ui.set_detail_studio(content.studio.clone().into());
    ui.set_detail_genres(content.genres.clone().into());
    ui.set_detail_genre_items(Rc::new(slint::VecModel::from(content.genre_items.clone())).into());
    ui.set_detail_tag_items(Rc::new(slint::VecModel::from(content.tag_items.clone())).into());
    ui.set_detail_resolution(content.resolution.clone().into());
    ui.set_detail_container(item.container.clone().unwrap_or_default().into());
    ui.set_detail_file_size(content.file_size.clone().into());
    ui.set_detail_provider(content.provider.clone().into());
    ui.set_detail_tech_expanded(false);
    ui.set_detail_thumbnail(artwork.card.thumbnail.clone());
    ui.set_detail_has_thumbnail(artwork.card.has_thumbnail);
    ui.set_detail_backdrop(artwork.cached_backdrop.clone().unwrap_or_default());
    ui.set_detail_has_backdrop(artwork.cached_backdrop.is_some());
    ui.set_detail_is_favorite(item.is_favorite);
    ui.set_detail_is_played(item.is_played);
    ui.set_detail_can_resume(content.can_resume);
    ui.set_detail_resume_text(content.resume_text.clone().into());
    let perf_model = Rc::new(slint::VecModel::from(content.performers.clone()));
    ui.set_detail_performers(perf_model.into());
    ui.set_detail_performer_cards(
        Rc::new(slint::VecModel::from(artwork.performer_cards.clone())).into(),
    );
    ui.set_detail_scroll_y(0.0);
}
