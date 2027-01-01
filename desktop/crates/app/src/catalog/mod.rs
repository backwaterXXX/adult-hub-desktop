use crate::{MainWindow, VideoCardData, VideoCardRowData};
use adult_hub_client::{TvItem, TvPersonRole};
use adult_hub_storage::LocalStore;
use slint::Model;
use std::rc::Rc;

mod cards;
mod thumbnails;
mod title;

pub(crate) use cards::{tv_item_to_card, tv_item_to_card_for_server};
pub(crate) use thumbnails::{
    ThumbnailRequest, fetch_card_thumbnail, fetch_card_thumbnail_sized,
    refresh_catalog_thumbnails_async, refresh_channel_thumbnails_async,
    refresh_home_thumbnails_async, retry_home_thumbnail_async, retry_thumbnail_async,
};
pub(crate) use title::{display_title, extract_title_tags_and_clean_title};

pub fn make_sample_person(name: &str) -> TvPersonRole {
    TvPersonRole {
        id: name.to_lowercase().replace(' ', "_"),
        name: name.to_string(),
        role: Some("Actor".to_string()),
        person_type: Some("Actor".to_string()),
        primary_image_tag: None,
    }
}

pub fn sample_catalog_tv_items() -> Vec<TvItem> {
    vec![
        TvItem {
            id: "sample".into(),
            title: "Local Demo Sample (1080p)".into(),
            overview: Some("Local MP4 test sample".into()),
            year: Some(2026),
            runtime_ticks: Some(100_000_000), // 10s
            genres: vec!["Sample".into()],
            studios: vec!["Local".into()],
            container: Some("mp4".into()),
            file_size_bytes: Some(120_000),
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        },
        TvItem {
            id: "sample2".into(),
            title: "Local Demo Sample 2 (880Hz Tone)".into(),
            overview: Some("Local MP4 test sample 2".into()),
            year: Some(2026),
            runtime_ticks: Some(150_000_000), // 15s
            genres: vec!["Sample".into()],
            studios: vec!["Local".into()],
            container: Some("mp4".into()),
            file_size_bytes: Some(350_000),
            width: Some(1280),
            height: Some(720),
            ..Default::default()
        },
        TvItem {
            id: "telegram:demo_channel:101".into(),
            title: "Channel Highlight #101".into(),
            overview: Some("Exclusive channel video".into()),
            year: Some(2026),
            runtime_ticks: Some(8_620_000_000), // 14m 22s = 862s
            genres: vec!["Channel".into()],
            studios: vec!["Neon Pulse".into()],
            people: vec![
                make_sample_person("Eva Green"),
                make_sample_person("Mia Ray"),
            ],
            provider_video_id: Some("demo_channel:101".into()),
            container: Some("mp4".into()),
            file_size_bytes: Some(450_000_000),
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        },
        TvItem {
            id: "telegram:demo_channel:102".into(),
            title: "Exclusive Scene #102".into(),
            overview: Some("Scene clip".into()),
            year: Some(2026),
            runtime_ticks: Some(15_400_000_000), // 25m 40s
            genres: vec!["Exclusive".into()],
            studios: vec!["4K Studios".into()],
            people: vec![make_sample_person("Lexi Luna")],
            is_favorite: true,
            is_played: true,
            provider_video_id: Some("demo_channel:102".into()),
            container: Some("mp4".into()),
            file_size_bytes: Some(850_000_000),
            width: Some(1920),
            height: Some(1080),
            ..Default::default()
        },
    ]
}

#[cfg(test)]
pub fn sample_catalog_items() -> Vec<VideoCardData> {
    sample_catalog_tv_items()
        .iter()
        .map(tv_item_to_card)
        .collect()
}

#[cfg(test)]
pub fn sample_channel_items() -> Vec<VideoCardData> {
    vec![
        VideoCardData {
            id: "telegram:channel_4k:1".into(),
            title: "4K Studios Channel - Top Clips".into(),
            genre: "".into(),
            duration: "32:15".into(),
            year: "2026".into(),
            is_played: false,
            provider: "telegram".into(),
            is_favorite: false,
            studio: "4K Studios".into(),
            progress: 0.0,
            has_thumbnail: false,
            thumbnail_state: "missing".into(),
            thumbnail: slint::Image::default(),
            card_index: 0,
            thumbnail_url: "".into(),
            fallback_thumbnail_url: "".into(),
            alternate_thumbnail_url: "".into(),
        },
        VideoCardData {
            id: "telegram:channel_vr:2".into(),
            title: "VR Scenes Channel - Volume 3".into(),
            genre: "".into(),
            duration: "45:00".into(),
            year: "2026".into(),
            is_played: false,
            provider: "telegram".into(),
            is_favorite: false,
            studio: "VR Scenes".into(),
            progress: 0.0,
            has_thumbnail: false,
            thumbnail_state: "missing".into(),
            thumbnail: slint::Image::default(),
            card_index: 1,
            thumbnail_url: "".into(),
            fallback_thumbnail_url: "".into(),
            alternate_thumbnail_url: "".into(),
        },
    ]
}

pub fn cards_to_rows(cards: &[VideoCardData], cols_per_row: usize) -> Vec<VideoCardRowData> {
    let mut rows = Vec::new();
    let cols = cols_per_row.clamp(1, 8);
    for chunk in cards.chunks(cols) {
        let mut row = VideoCardRowData {
            has_0: false,
            card_0: chunk.first().cloned().unwrap_or_default(),
            has_1: false,
            card_1: chunk.get(1).cloned().unwrap_or_default(),
            has_2: false,
            card_2: chunk.get(2).cloned().unwrap_or_default(),
            has_3: false,
            card_3: chunk.get(3).cloned().unwrap_or_default(),
            has_4: false,
            card_4: chunk.get(4).cloned().unwrap_or_default(),
            has_5: false,
            card_5: chunk.get(5).cloned().unwrap_or_default(),
            has_6: false,
            card_6: chunk.get(6).cloned().unwrap_or_default(),
            has_7: false,
            card_7: chunk.get(7).cloned().unwrap_or_default(),
        };
        if !chunk.is_empty() {
            row.has_0 = true;
        }
        if chunk.len() > 1 {
            row.has_1 = true;
        }
        if chunk.len() > 2 {
            row.has_2 = true;
        }
        if chunk.len() > 3 {
            row.has_3 = true;
        }
        if chunk.len() > 4 {
            row.has_4 = true;
        }
        if chunk.len() > 5 {
            row.has_5 = true;
        }
        if chunk.len() > 6 {
            row.has_6 = true;
        }
        if chunk.len() > 7 {
            row.has_7 = true;
        }
        rows.push(row);
    }
    rows
}

pub fn set_catalog_with_scroll_reset(
    ui: &MainWindow,
    items: Vec<VideoCardData>,
    reset_scroll: bool,
) {
    ui.set_catalog_has_more(false);
    if reset_scroll {
        ui.set_catalog_scroll_y(0.0);
        ui.set_catalog_anchor_index(0);
        ui.set_catalog_anchor_screen_y(0.0);
        ui.set_catalog_anchor_pending(false);
    }
    let mut indexed = items;
    for (i, card) in indexed.iter_mut().enumerate() {
        card.card_index = i as i32;
    }
    let rows = cards_to_rows(&indexed, ui.get_catalog_column_count() as usize);
    let rows_model = Rc::new(slint::VecModel::from(rows));
    ui.set_catalog_rows(rows_model.into());

    let model = Rc::new(slint::VecModel::from(indexed));
    ui.set_catalog_items(model.into());
}

pub fn set_catalog(ui: &MainWindow, items: Vec<VideoCardData>) {
    set_catalog_with_scroll_reset(ui, items, true);
}

pub fn set_catalog_preserving_scroll(ui: &MainWindow, items: Vec<VideoCardData>) {
    set_catalog_with_scroll_reset(ui, items, false);
}

/// Cards rendered per type in the sectioned "All" search tab: two rows of at
/// most eight columns. The typed tabs keep the full, paginated lists.
pub const SEARCH_SECTION_CAP: usize = 16;
const SEARCH_SECTION_COUNT: usize = 5;

/// Section index for a card provider, matching the order of the section
/// properties: movies, performers, studios, tags, channels.
pub fn search_section_bucket(provider: &str) -> usize {
    match provider {
        "performer" => 1,
        "studio" => 2,
        "genre" | "category" => 3,
        "telegram" => 4,
        _ => 0,
    }
}

/// Section index for a flat search tab kind, or `None` for the mixed tab.
pub fn search_filter_bucket(kind: &str) -> Option<usize> {
    match kind {
        "movies" => Some(0),
        "performers" => Some(1),
        "studios" => Some(2),
        "tags" => Some(3),
        "channels" => Some(4),
        _ => None,
    }
}

/// Bucket search-result cards into the capped per-type lists rendered in the
/// "All" tab. Classification matches `search_result_counts`, so a section and
/// its counter always describe the same rows. Each card keeps its flat-list
/// index so keyboard focus maps between the list and the sections.
fn split_search_sections(
    cards: impl IntoIterator<Item = VideoCardData>,
) -> [Vec<VideoCardData>; SEARCH_SECTION_COUNT] {
    let mut sections: [Vec<VideoCardData>; SEARCH_SECTION_COUNT] = Default::default();
    for (index, mut card) in cards.into_iter().enumerate() {
        card.card_index = index as i32;
        let bucket = search_section_bucket(&card.provider);
        if sections[bucket].len() < SEARCH_SECTION_CAP {
            sections[bucket].push(card);
        }
    }
    sections
}

pub fn set_search_sections(ui: &MainWindow, cards: impl IntoIterator<Item = VideoCardData>) {
    let [movies, performers, studios, tags, channels] = split_search_sections(cards);
    let to_model = |items: Vec<VideoCardData>| Rc::new(slint::VecModel::from(items)).into();
    ui.set_search_movies_section(to_model(movies));
    ui.set_search_performers_section(to_model(performers));
    ui.set_search_studios_section(to_model(studios));
    ui.set_search_tags_section(to_model(tags));
    ui.set_search_channels_section(to_model(channels));
}

pub fn set_channel_catalog(ui: &MainWindow, items: Vec<VideoCardData>) {
    ui.set_channel_has_more(false);
    ui.set_channel_scroll_y(0.0);
    ui.set_channel_anchor_index(0);
    ui.set_channel_anchor_screen_y(0.0);
    ui.set_channel_anchor_pending(false);
    let mut indexed = items;
    for (i, card) in indexed.iter_mut().enumerate() {
        card.card_index = i as i32;
    }
    let rows = cards_to_rows(&indexed, ui.get_channel_column_count() as usize);
    let rows_model = Rc::new(slint::VecModel::from(rows));
    ui.set_channel_rows(rows_model.into());

    let model = Rc::new(slint::VecModel::from(indexed));
    ui.set_channel_items(model.into());
}

fn set_row_card(row: &mut VideoCardRowData, column: usize, card: VideoCardData) {
    match column {
        0 => {
            row.has_0 = true;
            row.card_0 = card;
        }
        1 => {
            row.has_1 = true;
            row.card_1 = card;
        }
        2 => {
            row.has_2 = true;
            row.card_2 = card;
        }
        3 => {
            row.has_3 = true;
            row.card_3 = card;
        }
        4 => {
            row.has_4 = true;
            row.card_4 = card;
        }
        5 => {
            row.has_5 = true;
            row.card_5 = card;
        }
        6 => {
            row.has_6 = true;
            row.card_6 = card;
        }
        7 => {
            row.has_7 = true;
            row.card_7 = card;
        }
        _ => unreachable!("grid rows have at most eight cards"),
    }
}

fn append_grid_page(
    cards_model: &slint::ModelRc<VideoCardData>,
    rows_model: &slint::ModelRc<VideoCardRowData>,
    cards: Vec<VideoCardData>,
    columns: usize,
) -> bool {
    let Some(cards_vec) = cards_model
        .as_any()
        .downcast_ref::<slint::VecModel<VideoCardData>>()
    else {
        return false;
    };
    let Some(rows_vec) = rows_model
        .as_any()
        .downcast_ref::<slint::VecModel<VideoCardRowData>>()
    else {
        return false;
    };

    let old_len = cards_vec.row_count();
    if cards.len() < old_len
        || (0..old_len).any(|index| {
            cards_vec
                .row_data(index)
                .as_ref()
                .map(|card| card.id.as_str())
                != cards.get(index).map(|card| card.id.as_str())
        })
    {
        return false;
    }

    let columns = columns.clamp(1, 8);
    let appended = cards
        .into_iter()
        .skip(old_len)
        .enumerate()
        .map(|(offset, mut card)| {
            card.card_index = (old_len + offset) as i32;
            card
        })
        .collect::<Vec<_>>();
    if appended.is_empty() {
        return true;
    }

    let fill_tail = if old_len > 0 && old_len % columns != 0 {
        let row_index = old_len / columns;
        let Some(mut row) = rows_vec.row_data(row_index) else {
            return false;
        };
        let start_column = old_len % columns;
        let fill = (columns - start_column).min(appended.len());
        for (offset, card) in appended.iter().take(fill).enumerate() {
            set_row_card(&mut row, start_column + offset, card.clone());
        }
        rows_vec.set_row_data(row_index, row);
        fill
    } else {
        0
    };

    cards_vec.extend_from_slice(&appended);

    for chunk in appended[fill_tail..].chunks(columns) {
        rows_vec.push(cards_to_rows(chunk, columns).remove(0));
    }
    true
}

pub fn append_catalog_page(ui: &MainWindow, cards: Vec<VideoCardData>) {
    if !append_grid_page(
        &ui.get_catalog_items(),
        &ui.get_catalog_rows(),
        cards.clone(),
        ui.get_catalog_column_count() as usize,
    ) {
        let previous = ui.get_catalog_items();
        let anchor_id = previous
            .row_data(ui.get_catalog_anchor_index().max(0) as usize)
            .map(|card| card.id);
        let anchor_screen_y = ui.get_catalog_anchor_screen_y();
        set_catalog(ui, cards);
        if let Some(anchor_id) = anchor_id
            && let Some(index) = (0..ui.get_catalog_items().row_count()).find(|index| {
                ui.get_catalog_items()
                    .row_data(*index)
                    .is_some_and(|card| card.id == anchor_id)
            })
        {
            ui.set_catalog_anchor_index(index as i32);
            ui.set_catalog_anchor_screen_y(anchor_screen_y);
            ui.set_catalog_anchor_pending(true);
        }
    }
}

pub fn append_channel_page(ui: &MainWindow, cards: Vec<VideoCardData>) {
    if !append_grid_page(
        &ui.get_channel_items(),
        &ui.get_channel_rows(),
        cards.clone(),
        ui.get_channel_column_count() as usize,
    ) {
        let previous = ui.get_channel_items();
        let anchor_id = previous
            .row_data(ui.get_channel_anchor_index().max(0) as usize)
            .map(|card| card.id);
        let anchor_screen_y = ui.get_channel_anchor_screen_y();
        set_channel_catalog(ui, cards);
        if let Some(anchor_id) = anchor_id
            && let Some(index) = (0..ui.get_channel_items().row_count()).find(|index| {
                ui.get_channel_items()
                    .row_data(*index)
                    .is_some_and(|card| card.id == anchor_id)
            })
        {
            ui.set_channel_anchor_index(index as i32);
            ui.set_channel_anchor_screen_y(anchor_screen_y);
            ui.set_channel_anchor_pending(true);
        }
    }
}

pub fn reflow_grid(ui: &MainWindow, catalog_columns: usize, channel_columns: usize) {
    let catalog = ui.get_catalog_items();
    let catalog_cards = (0..catalog.row_count())
        .filter_map(|index| catalog.row_data(index))
        .collect::<Vec<_>>();
    let catalog_rows = Rc::new(slint::VecModel::from(cards_to_rows(
        &catalog_cards,
        catalog_columns,
    )));
    ui.set_catalog_rows(catalog_rows.into());

    let channels = ui.get_channel_items();
    let channel_cards = (0..channels.row_count())
        .filter_map(|index| channels.row_data(index))
        .collect::<Vec<_>>();
    let channel_rows = Rc::new(slint::VecModel::from(cards_to_rows(
        &channel_cards,
        channel_columns,
    )));
    ui.set_channel_rows(channel_rows.into());
}

/// The settings `filter_catalog_items` runs on, read once so a paged or
/// multi-category load filters every page against the same snapshot instead
/// of querying the store per iteration.
#[derive(Debug, Default, Clone)]
pub struct CatalogFilterSet {
    excluded_tags: Vec<String>,
    excluded_tags_lower: Vec<String>,
    hidden_channels: Vec<String>,
    unstarted_only: bool,
}

impl CatalogFilterSet {
    pub fn from_store(local_store: &LocalStore) -> Self {
        let excluded_tags = local_store.get_excluded_tags().unwrap_or_default();
        let excluded_tags_lower = excluded_tags
            .iter()
            .map(|tag| tag.to_lowercase())
            .collect::<Vec<_>>();
        Self {
            excluded_tags,
            excluded_tags_lower,
            hidden_channels: local_store.get_hidden_channels().unwrap_or_default(),
            unstarted_only: false,
        }
    }

    /// The same snapshot, additionally rejecting titles that were started but not
    /// finished. That is the meaning of Home's Random Picks chip, and no catalog
    /// parameter expresses it, so a draw that has to fill a row of cards needs the
    /// rule per row rather than after the fact.
    pub fn with_unstarted_only(mut self, unstarted_only: bool) -> Self {
        self.unstarted_only = unstarted_only;
        self
    }

    /// A snapshot with only excluded tags, for callers that cannot reach a store.
    #[cfg(test)]
    pub(crate) fn with_excluded_tags(excluded_tags: &[&str]) -> Self {
        Self {
            excluded_tags: excluded_tags.iter().map(|tag| (*tag).to_string()).collect(),
            excluded_tags_lower: excluded_tags.iter().map(|tag| tag.to_lowercase()).collect(),
            hidden_channels: Vec::new(),
            unstarted_only: false,
        }
    }

    /// True when no filtering is configured, so every item passes.
    pub fn is_noop(&self) -> bool {
        self.excluded_tags.is_empty() && self.hidden_channels.is_empty() && !self.unstarted_only
    }

    /// Whether one item survives the snapshot. A draw that refills itself slice
    /// by slice needs the predicate per row; `filter_catalog_items_with` applies
    /// exactly this test to a whole list, so the two can never disagree.
    pub fn accepts(&self, item: &TvItem) -> bool {
        if self.is_noop() {
            return true;
        }
        let title_lower = item.title.to_lowercase();
        let matches_excluded_tag = self
            .excluded_tags
            .iter()
            .zip(self.excluded_tags_lower.iter())
            .any(|(excluded, excluded_lower)| {
                item.genres
                    .iter()
                    .chain(item.tags.iter())
                    .any(|value| value.eq_ignore_ascii_case(excluded))
                    || title_lower.contains(excluded_lower.as_str())
                    || item
                        .people
                        .iter()
                        .any(|person| person.name.eq_ignore_ascii_case(excluded))
            });
        if matches_excluded_tag {
            return false;
        }
        // "Not started yet" is a property of the row itself, not of the channel
        // it came from: a title without a provider id is checked by it too.
        // Otherwise a film that was started but not finished would slip through
        // the rule that is meant to keep it out of the shelf.
        if self.unstarted_only && (item.is_played || item.playback_position_ticks != 0) {
            return false;
        }
        let Some(prov_id) = &item.provider_video_id else {
            return true;
        };
        let Some(channel) = prov_id.split(':').next() else {
            return true;
        };
        if self
            .hidden_channels
            .iter()
            .any(|hidden| hidden.eq_ignore_ascii_case(channel))
        {
            return false;
        }
        true
    }
}

/// Filters items against a pre-read snapshot of the excluded tags and hidden
/// channels. The predicate is the one `filter_catalog_items` applies.
pub fn filter_catalog_items_with(set: &CatalogFilterSet, items: Vec<TvItem>) -> Vec<TvItem> {
    if set.is_noop() {
        return items;
    }
    items.into_iter().filter(|item| set.accepts(item)).collect()
}

pub fn filter_catalog_items(items: Vec<TvItem>, local_store: &LocalStore) -> Vec<TvItem> {
    filter_catalog_items_with(&CatalogFilterSet::from_store(local_store), items)
}

pub fn aggregate_studio_items(items: Vec<TvItem>) -> Vec<TvItem> {
    let mut result: Vec<TvItem> = Vec::with_capacity(items.len());
    let mut title_to_index: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

    for item in items {
        if !seen_ids.insert(item.id.clone()) {
            continue;
        }

        let title_clean = item.title.trim().to_lowercase();
        if title_clean.is_empty() {
            result.push(item);
            continue;
        }

        let provider_key = item
            .source_provider
            .as_deref()
            .map(|p| p.trim().to_lowercase())
            .unwrap_or_else(|| "adult_hub".to_string());
        let norm_key = format!("{provider_key}:{title_clean}");

        if let Some(&existing_idx) = title_to_index.get(&norm_key) {
            let existing = &mut result[existing_idx];
            if existing.primary_image_tag.is_none() && item.primary_image_tag.is_some() {
                existing.primary_image_tag = item.primary_image_tag;
            }
            if existing.backdrop_image_tag.is_none() && item.backdrop_image_tag.is_some() {
                existing.backdrop_image_tag = item.backdrop_image_tag;
            }
            existing.child_count = match (existing.child_count, item.child_count) {
                (Some(c1), Some(c2)) => Some(c1 + c2),
                (Some(c1), None) => Some(c1),
                (None, Some(c2)) => Some(c2),
                (None, None) => None,
            };
            let alias_tag = format!("alias_id:{}", item.id);
            if !existing.tags.contains(&alias_tag) {
                existing.tags.push(alias_tag);
            }
        } else {
            title_to_index.insert(norm_key, result.len());
            result.push(item);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unstarted_rule_holds_for_rows_without_a_provider_id() {
        // A title from the ordinary catalog carries no provider id, so the
        // channel check has nothing to say about it. The "not started yet" rule
        // is about the row itself and has to be applied all the same: a film
        // that was started and not finished must not reach a shelf that asks
        // for unstarted titles.
        let unstarted = CatalogFilterSet::from_store(&LocalStore::open_in_memory().expect("store"))
            .with_unstarted_only(true);
        let mut item = TvItem {
            id: "row-1".into(),
            title: "A film".into(),
            ..Default::default()
        };
        assert!(item.provider_video_id.is_none(), "the row has no channel");

        assert!(
            unstarted.accepts(&item),
            "a film nobody started belongs in the shelf"
        );

        item.playback_position_ticks = 12_345;
        assert!(
            !unstarted.accepts(&item),
            "a film that was started belongs nowhere in the shelf"
        );

        item.playback_position_ticks = 0;
        item.is_played = true;
        assert!(
            !unstarted.accepts(&item),
            "a finished film belongs nowhere in the shelf"
        );
    }

    #[test]
    fn the_unstarted_rule_still_reaches_a_row_with_a_channel() {
        let set = CatalogFilterSet::from_store(&LocalStore::open_in_memory().expect("store"))
            .with_unstarted_only(true);
        let mut item = TvItem {
            id: "row-2".into(),
            title: "A film".into(),
            provider_video_id: Some("telegram:12345".into()),
            ..Default::default()
        };
        assert!(set.accepts(&item), "an unstarted film is kept");

        item.playback_position_ticks = 1;
        assert!(
            !set.accepts(&item),
            "a film that was started belongs nowhere in the shelf"
        );
    }

    #[test]
    fn test_aggregate_studio_items() {
        let s1 = TvItem {
            id: "studio-1".into(),
            title: "Active Duty".into(),
            child_count: Some(15),
            primary_image_tag: Some("tag-1".into()),
            ..Default::default()
        };
        let s2 = TvItem {
            id: "studio-2".into(),
            title: "active duty".into(),
            child_count: Some(10),
            backdrop_image_tag: Some("backdrop-2".into()),
            ..Default::default()
        };
        let s3 = TvItem {
            id: "studio-1".into(), // Duplicate id
            title: "Active Duty".into(),
            child_count: Some(5),
            ..Default::default()
        };
        let s4 = TvItem {
            id: "studio-4".into(),
            title: "Active Duty Live".into(), // Distinct studio
            child_count: Some(3),
            ..Default::default()
        };

        let aggregated = aggregate_studio_items(vec![s1, s2, s3, s4]);
        assert_eq!(aggregated.len(), 2);
        assert_eq!(aggregated[0].title, "Active Duty");
        assert_eq!(aggregated[0].child_count, Some(25));
        assert_eq!(aggregated[0].primary_image_tag.as_deref(), Some("tag-1"));
        assert_eq!(
            aggregated[0].backdrop_image_tag.as_deref(),
            Some("backdrop-2")
        );
        assert!(
            aggregated[0]
                .tags
                .contains(&"alias_id:studio-2".to_string())
        );
        assert_eq!(aggregated[1].title, "Active Duty Live");
        assert_eq!(aggregated[1].child_count, Some(3));
    }

    #[test]
    fn performer_filmography_grid_columns_and_card_width() {
        let gap = 16.0f32;
        let base_card = 200.0f32;
        let min_w = 160.0f32;
        let zoom = 1.0f32;
        let content_pad = 24.0f32;
        let gutter = 16.0f32;

        let calc_cols = |avail: f32| -> i32 {
            let eff_min = min_w.max(base_card * zoom);
            let n = ((avail + gap) / (eff_min + gap)).floor() as i32;
            n.clamp(1, 8)
        };
        let calc_card_w =
            |avail: f32, cols: i32| -> f32 { (avail - (cols - 1) as f32 * gap) / cols as f32 };

        let visible_width = 1180.0f32;

        // Without scrollbar gutter reservation (old bug):
        let old_avail = visible_width - 2.0 * content_pad;
        let old_cols = calc_cols(old_avail);
        let old_card_w = calc_card_w(old_avail, old_cols);
        assert!(5.0 * old_card_w + 4.0 * gap > visible_width - 2.0 * content_pad - gutter);

        // With scrollbar gutter reservation (fixed):
        let new_avail = (visible_width - 2.0 * content_pad - gutter).max(240.0);
        let new_cols = calc_cols(new_avail);
        let new_card_w = calc_card_w(new_avail, new_cols);
        let total_row_w = new_cols as f32 * new_card_w + (new_cols - 1) as f32 * gap;
        assert!((total_row_w - new_avail).abs() < 0.001);
        assert!(total_row_w + 2.0 * content_pad + gutter <= visible_width);

        let total_items = 39;
        let full_rows = total_items / new_cols;
        let last_row_items = total_items % new_cols;
        assert_eq!(full_rows, 7);
        assert_eq!(last_row_items, 4);
    }
}
