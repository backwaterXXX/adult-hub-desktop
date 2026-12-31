use crate::MainWindow;
use adult_hub_client::TvItem;
use adult_hub_storage::LocalStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Server-side quality tier requested from the catalog API.
///
/// The backend owns the definition (resolution and bitrate); the client must
/// never re-derive quality from file size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum QualityTier {
    #[default]
    All,
    Low,
    Medium,
    High,
}

impl QualityTier {
    /// Value for the `quality` query parameter; `None` means no filter.
    pub(super) fn query(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
        }
    }

    /// Clicking the active chip clears the filter.
    pub(super) fn toggled(self, tier: Self) -> Self {
        if self == tier { Self::All } else { tier }
    }

    /// Index used by the UI chips (0 = no filter).
    pub(super) fn index(self) -> i32 {
        match self {
            Self::All => 0,
            Self::Low => 1,
            Self::Medium => 2,
            Self::High => 3,
        }
    }
}

/// Sort order for the performer list. The server owns name/video-count sorting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum PerformerSort {
    #[default]
    NameAsc,
    NameDesc,
    VideoCount,
}

impl PerformerSort {
    /// `(sort, direction)` parameters for `/api/v1/catalog/performers`.
    pub(super) fn query(self) -> (&'static str, &'static str) {
        match self {
            Self::NameAsc => ("name", "asc"),
            Self::NameDesc => ("name", "desc"),
            Self::VideoCount => ("video_count", "desc"),
        }
    }

    pub(super) fn index(self) -> i32 {
        match self {
            Self::NameAsc => 0,
            Self::NameDesc => 1,
            Self::VideoCount => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct CatalogFilters {
    pub(super) sort: u8,
    pub(super) descending: bool,
    pub(super) unwatched: bool,
    pub(super) favorites_only: bool,
    pub(super) quality: QualityTier,
    pub(super) duration: u8,
    pub(super) genre: String,
    pub(super) genre_id: String,
    pub(super) studio: String,
    pub(super) studio_id: String,
    pub(super) performer: String,
    pub(super) performer_id: String,
    pub(super) performer_letter: String,
    pub(super) performer_photo_only: bool,
    pub(super) performer_sort: PerformerSort,
    /// Server-side "already watched" filter. Mutually exclusive with
    /// `unwatched`; selecting one clears the other.
    pub(super) watched: bool,
    /// Exact release year. `None` means "no year restriction", which keeps
    /// videos without a release date in the list.
    pub(super) year: Option<i32>,
    /// Minimum video height in pixels, as the server understands it.
    pub(super) min_height: Option<u32>,
    /// Only videos added within this many days.
    pub(super) recent_days: Option<u32>,
    /// Exact server-side duration bounds in seconds. The coarse `duration`
    /// chip stays a local bucket; these two carry a discovery row's own
    /// bounds so "Show more" opens the same list the row showed.
    pub(super) min_duration: Option<u64>,
    pub(super) max_duration: Option<u64>,
}

#[derive(Clone)]
pub(super) struct CatalogFilterChoice {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) selected: bool,
}

impl Default for CatalogFilters {
    fn default() -> Self {
        Self {
            sort: 0,
            descending: true,
            unwatched: false,
            favorites_only: false,
            quality: QualityTier::All,
            duration: 0,
            genre: String::new(),
            genre_id: String::new(),
            studio: String::new(),
            studio_id: String::new(),
            performer: String::new(),
            performer_id: String::new(),
            performer_letter: String::new(),
            performer_photo_only: false,
            performer_sort: PerformerSort::NameAsc,
            watched: false,
            year: None,
            min_height: None,
            recent_days: None,
            min_duration: None,
            max_duration: None,
        }
    }
}

impl CatalogFilters {
    #[cfg(test)]
    pub(super) fn sort_by(&self) -> &'static str {
        match self.sort {
            1 => "SortName",
            2 => "Runtime",
            _ => "DateCreated",
        }
    }

    pub(super) fn active_filter_count(&self, category: &str) -> i32 {
        if category == "Performers" {
            let mut count = 0;
            if !self.performer_letter.is_empty() {
                count += 1;
            }
            return count;
        }
        let mut count = 0;
        if self.unwatched || self.watched {
            count += 1;
        }
        if self.year.is_some() {
            count += 1;
        }
        if self.min_height.is_some() {
            count += 1;
        }
        if self.recent_days.is_some() {
            count += 1;
        }
        if self.min_duration.is_some() || self.max_duration.is_some() {
            count += 1;
        }
        if self.favorites_only && category != "Favorites" {
            count += 1;
        }
        if self.quality != QualityTier::All {
            count += 1;
        }
        if self.duration > 0 {
            count += 1;
        }
        if !self.genre.is_empty() || !self.genre_id.is_empty() {
            count += 1;
        }
        if !self.studio.is_empty() || !self.studio_id.is_empty() {
            count += 1;
        }
        if !self.performer.is_empty() || !self.performer_id.is_empty() {
            count += 1;
        }
        count
    }

    /// Duration bucket; see [`duration_bucket_accepts`] for the rule.
    pub(super) fn duration_accepts(&self, item: &TvItem) -> bool {
        duration_bucket_accepts(self.duration, item.runtime_ticks)
    }

    /// Local safety net for the watch-state filters.
    ///
    /// 0.8.0 filters these server-side (`unwatched_only` / `watched_only`), but
    /// an older server ignores both parameters and answers a full page. Keeping
    /// the client-side rule means the chip never claims a filter the visible
    /// list does not have.
    pub(super) fn watched_accepts(&self, item: &TvItem) -> bool {
        if self.watched {
            return item.is_played;
        }
        !self.unwatched || !item.is_played
    }

    /// Local safety net for the metadata filters.
    ///
    /// A restriction the user did not choose never excludes a row; when they
    /// did choose one, a row whose metadata cannot answer it is kept, because
    /// "no release date on record" is not the same as "not from 2024".
    pub(super) fn metadata_accepts(&self, item: &TvItem) -> bool {
        if let Some(year) = self.year {
            if item.year.is_some_and(|value| value != year) {
                return false;
            }
        }
        if let Some(min_height) = self.min_height {
            if item.height.is_some_and(|value| value < min_height) {
                return false;
            }
        }
        true
    }

    /// Selecting one watch-state chip clears the other: the pair is exclusive.
    pub(super) fn set_watched_only(&mut self, watched: bool) {
        self.watched = watched;
        if watched {
            self.unwatched = false;
        }
    }

    pub(super) fn set_unwatched_only(&mut self, unwatched: bool) {
        self.unwatched = unwatched;
        if unwatched {
            self.watched = false;
        }
    }

    pub(super) fn accepts(&self, item: &TvItem) -> bool {
        if self.favorites_only && !item.is_favorite {
            return false;
        }
        if !self.duration_accepts(item) {
            return false;
        }
        // Quality is resolved by the server (resolution or bitrate); deriving it
        // from the file size here is exactly the bug the server filter replaced.
        if !self.watched_accepts(item) {
            return false;
        }
        if !self.metadata_accepts(item) {
            return false;
        }
        if !self.genre.is_empty()
            && !item
                .genres
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&self.genre))
        {
            return false;
        }
        if !self.studio.is_empty()
            && !item
                .studios
                .iter()
                .any(|value| value.eq_ignore_ascii_case(&self.studio))
        {
            return false;
        }
        if (!self.performer.is_empty() || !self.performer_id.is_empty())
            && !item.people.iter().any(|person| {
                (!self.performer.is_empty() && person.name.eq_ignore_ascii_case(&self.performer))
                    || (!self.performer_id.is_empty() && person.id == self.performer_id)
            })
        {
            return false;
        }
        true
    }
}

/// Catalog duration bucket edges in seconds. The endpoint compares durations
/// with closed bounds (`min_duration` is `>=`, `max_duration` is `<=`), so the
/// buckets are stated the same way: Short ends one second before 15:00, Medium
/// covers 15:00 through 60:00 and Long starts at 60:01.
pub(crate) const SHORT_MAX_SECONDS: i64 = 15 * 60 - 1;
pub(crate) const MEDIUM_MIN_SECONDS: i64 = 15 * 60;
pub(crate) const MEDIUM_MAX_SECONDS: i64 = 60 * 60;
pub(crate) const LONG_MIN_SECONDS: i64 = 60 * 60 + 1;

/// The duration bucket rule shared by the catalog chips and the channel
/// filter (one implementation, so both surfaces agree).
///
/// Bucket 0 keeps everything. Unknown or zero runtimes stay visible: the
/// server does not always report a length, and failing closed hid those rows
/// from every bucket, emptying the grid instead of filtering it. Otherwise
/// 1 = under 15 minutes, 2 = 15-60 minutes, 3 = over 60 minutes; any other
/// value (a stale persisted filter) also keeps the row.
///
/// The comparison is in seconds rather than whole minutes because truncating
/// first moved 60:01 into the middle bucket and, worse, put every clip shorter
/// than a minute in all three buckets at once: a rounded-down `0` was read as
/// "no duration on record".
pub(crate) fn duration_bucket_accepts(bucket: u8, runtime_ticks: Option<i64>) -> bool {
    if bucket == 0 {
        return true;
    }
    let Some(seconds) = runtime_ticks.map(|ticks| ticks / 10_000_000) else {
        return true;
    };
    if seconds <= 0 {
        // A zero-length runtime is a missing duration, not a short clip.
        return true;
    }
    match bucket {
        1 => seconds <= SHORT_MAX_SECONDS,
        2 => (MEDIUM_MIN_SECONDS..=MEDIUM_MAX_SECONDS).contains(&seconds),
        3 => seconds >= LONG_MIN_SECONDS,
        _ => true,
    }
}

pub(super) fn get_category_filters(
    filters_map: &Arc<Mutex<std::collections::HashMap<String, CatalogFilters>>>,
    category: &str,
) -> CatalogFilters {
    filters_map
        .lock()
        .unwrap()
        .get(category)
        .cloned()
        .unwrap_or_default()
}

pub(super) fn set_category_filters(
    filters_map: &Arc<Mutex<std::collections::HashMap<String, CatalogFilters>>>,
    category: &str,
    filters: CatalogFilters,
) {
    filters_map
        .lock()
        .unwrap()
        .insert(category.to_string(), filters);
}

pub(super) fn sync_catalog_filters_to_ui(
    ui: &MainWindow,
    category: &str,
    filters: &CatalogFilters,
) {
    if category == "Performers" {
        ui.set_performer_letter(filters.performer_letter.clone().into());
        ui.set_performers_photo_only(filters.performer_photo_only);
        ui.set_performer_sort_index(filters.performer_sort.index());
    }
    let (sort, duration) = catalog_filter_labels(filters);
    ui.set_catalog_sort_label(sort.into());
    ui.set_catalog_sort_descending(filters.descending);
    ui.set_catalog_unwatched_only(filters.unwatched);
    ui.set_catalog_favorites_only(filters.favorites_only);
    ui.set_catalog_quality_index(filters.quality.index());
    ui.set_catalog_duration_label(duration.into());
    ui.set_catalog_genre_query(filters.genre.clone().into());
    ui.set_catalog_studio_query(filters.studio.clone().into());
    ui.set_catalog_performer_query(filters.performer.clone().into());
    ui.set_catalog_active_filter_count(filters.active_filter_count(category));
    ui.set_catalog_watched_only(filters.watched);
    let (year, resolution, recency) = extended_filter_labels(filters);
    ui.set_catalog_year_label(year.into());
    ui.set_catalog_resolution_label(resolution.into());
    ui.set_catalog_recent_label(recency.into());
}

/// Human labels for the 0.8.0 filter chips.
///
/// Empty labels mean "no restriction"; the UI hides the chip rather than
/// showing a value the user did not pick, and a resolution floor is described
/// in pixels because the client must not re-derive a quality tier.
pub(super) fn extended_filter_labels(filters: &CatalogFilters) -> (String, String, String) {
    let year = filters
        .year
        .map(|year| year.to_string())
        .unwrap_or_default();
    let resolution = filters
        .min_height
        .map(|height| format!("{height}p+"))
        .unwrap_or_default();
    let recency = match filters.recent_days {
        Some(days) if days % 7 == 0 => format!("{}w", days / 7),
        Some(days) => format!("{days}d"),
        None => String::new(),
    };
    (year, resolution, recency)
}

/// Years offered by the "Year" chip, newest first. A fixed list keeps the
/// control deterministic (no clock dependency in the UI) and short enough to
/// cycle with one click; `None` clears the restriction.
pub(super) const FILTER_YEARS: [i32; 8] = [2026, 2025, 2024, 2023, 2022, 2021, 2020, 2015];

/// Height floors offered by the "Resolution" chip, in pixels.
pub(super) const FILTER_HEIGHTS: [u32; 3] = [720, 1080, 2160];

/// Recency windows offered by the "Recent" chip, in days.
pub(super) const FILTER_RECENT_DAYS: [u32; 3] = [7, 30, 90];

/// Next value in a cycle, wrapping back to `None` after the last entry.
fn cycle_optional<T: Copy + PartialEq>(current: Option<T>, options: &[T]) -> Option<T> {
    match current {
        None => options.first().copied(),
        Some(value) => match options.iter().position(|option| *option == value) {
            Some(index) if index + 1 < options.len() => Some(options[index + 1]),
            // An unknown value (for example one carried in from a discovery
            // row) restarts the cycle instead of getting stuck on it.
            _ => None,
        },
    }
}

impl CatalogFilters {
    /// Drops the filters only a 0.8.0 server can apply.
    ///
    /// Called when the connected server is known not to support them: leaving
    /// them set would show a chip claiming a restriction the list does not have.
    pub(super) fn clear_extended(&mut self) {
        self.watched = false;
        self.year = None;
        self.min_height = None;
        self.recent_days = None;
        self.min_duration = None;
        self.max_duration = None;
    }

    /// True when any extended (0.8.0-only) filter is selected.
    pub(super) fn uses_extended(&self) -> bool {
        self.watched
            || self.year.is_some()
            || self.min_height.is_some()
            || self.recent_days.is_some()
            || self.min_duration.is_some()
            || self.max_duration.is_some()
    }

    pub(super) fn cycle_year(&mut self) {
        self.year = cycle_optional(self.year, &FILTER_YEARS);
    }

    pub(super) fn cycle_min_height(&mut self) {
        self.min_height = cycle_optional(self.min_height, &FILTER_HEIGHTS);
    }

    pub(super) fn cycle_recent_days(&mut self) {
        self.recent_days = cycle_optional(self.recent_days, &FILTER_RECENT_DAYS);
    }
}

pub(super) fn catalog_filter_labels(filters: &CatalogFilters) -> (String, String) {
    let sort = match filters.sort {
        1 => "Title",
        2 => "Duration",
        _ => "Date added",
    };
    let duration = match filters.duration {
        1 => "Short",
        2 => "Medium",
        3 => "Long",
        _ => "Any length",
    };
    (sort.into(), duration.into())
}

/// Key holding the per-category filter map in the local settings store.
pub(super) const CATALOG_FILTERS_SETTING: &str = "catalog_filters_v1";

/// Load the per-category filters saved by the previous run.
pub(super) fn load_catalog_filters(store: &LocalStore) -> HashMap<String, CatalogFilters> {
    store
        .get_setting(CATALOG_FILTERS_SETTING)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str::<HashMap<String, CatalogFilters>>(&json).ok())
        .unwrap_or_default()
}

/// Persist the per-category filter map; failures are not worth interrupting a click.
pub(super) fn save_catalog_filters(store: &LocalStore, filters: &HashMap<String, CatalogFilters>) {
    if let Ok(json) = serde_json::to_string(filters) {
        let _ = store.set_setting(CATALOG_FILTERS_SETTING, &json);
    }
}

/// Next sort option in the UI cycle, with the direction that order implies.
///
/// 0 = date added (newest first), 1 = title (A-Z), 2 = duration (longest
/// first). There is no rating sort: the API does not expose one, so offering it
/// only produced a silent fallback to "latest".
pub(super) fn next_catalog_sort(current: u8) -> (u8, bool) {
    let next = (current + 1) % 3;
    (next, next != 1)
}
