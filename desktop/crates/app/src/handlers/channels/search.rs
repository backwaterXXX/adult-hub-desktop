//! Channel search: the local filter/sort helper and the search handler.
use super::*;

use crate::MainWindow;
use crate::catalog::{refresh_channel_thumbnails_async, set_channel_catalog, tv_item_to_card};
use crate::handlers::browsing::duration_bucket_accepts;
use adult_hub_client::TvItem;
use slint::ComponentHandle;
use std::sync::atomic::Ordering;

pub(super) fn filter_sort_channel_items(
    mut items: Vec<TvItem>,
    query: &str,
    duration_filter: u8,
    sort_mode: u8,
) -> Vec<TvItem> {
    let query = query.trim().to_lowercase();
    items.retain(|item| {
        let matches_query = query.is_empty()
            || item.title.to_lowercase().contains(&query)
            || item
                .overview
                .as_ref()
                .is_some_and(|overview| overview.to_lowercase().contains(&query))
            || item
                .studios
                .iter()
                .any(|studio| studio.to_lowercase().contains(&query))
            || item
                .people
                .iter()
                .any(|person| person.name.to_lowercase().contains(&query));
        if !matches_query {
            return false;
        }
        // Shared with the catalog chips, so an unknown runtime stays visible
        // here too instead of silently vanishing from every bucket.
        duration_bucket_accepts(duration_filter, item.runtime_ticks)
    });
    match sort_mode {
        1 => items.sort_by(|a, b| {
            b.runtime_ticks
                .unwrap_or(0)
                .cmp(&a.runtime_ticks.unwrap_or(0))
                .then_with(|| b.id.cmp(&a.id))
        }),
        2 => items.sort_by(|a, b| {
            a.runtime_ticks
                .filter(|ticks| *ticks > 0)
                .unwrap_or(i64::MAX)
                .cmp(
                    &b.runtime_ticks
                        .filter(|ticks| *ticks > 0)
                        .unwrap_or(i64::MAX),
                )
                .then_with(|| a.id.cmp(&b.id))
        }),
        _ => {}
    }
    items
}

/// Local search over the loaded channel grid.
pub(super) fn install_channel_search_handler(ui: &MainWindow, state: &ChannelHandlerState) {
    let local_store = state.local_store.clone();
    let channel_items_cache = state.channel_items_cache.clone();
    let channel_generation = state.channel_generation.clone();
    let channel_sort_mode = state.channel_sort_mode.clone();
    let channel_duration_filter = state.channel_duration_filter.clone();

    // Search Channel Videos
    {
        let weak = ui.as_weak();
        let channel_items_cache = channel_items_cache.clone();
        let channel_generation = channel_generation.clone();
        let channel_sort_mode = channel_sort_mode.clone();
        let channel_duration_filter = channel_duration_filter.clone();
        let local_store = local_store.clone();

        ui.on_search_channel_videos(move |query| {
            let Some(ui) = weak.upgrade() else { return };
            let request_id = channel_generation.fetch_add(1, Ordering::SeqCst) + 1;
            let channel_generation = channel_generation.clone();
            let raw_q = query.to_string();
            let trimmed = raw_q.trim();
            if !trimmed.is_empty() {
                let _ = local_store.add_search_query_context("channels", trimmed);
                super::super::browsing::refresh_recent_searches_for_context(&ui, &local_store);
            }
            let q = trimmed.to_lowercase();
            let all = channel_items_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let filtered = filter_sort_channel_items(
                all,
                &q,
                *channel_duration_filter
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                *channel_sort_mode
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            ui.set_channel_loading(false);

            let cards = filtered.iter().map(tv_item_to_card).collect::<Vec<_>>();
            set_channel_catalog(&ui, cards.clone());
            refresh_channel_thumbnails_async(
                weak.clone(),
                cards,
                channel_items_cache.clone(),
                channel_generation,
                request_id,
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_duration_filter_keeps_rows_without_a_known_runtime() {
        // Regression: the channel grid used to drop every row whose runtime the
        // resolver did not report, so a duration filter could empty it.
        let unknown = TvItem {
            id: "unknown".into(),
            title: "No runtime".into(),
            runtime_ticks: None,
            ..Default::default()
        };
        let zero = TvItem {
            id: "zero".into(),
            title: "Zero runtime".into(),
            runtime_ticks: Some(0),
            ..Default::default()
        };
        for bucket in 0..=3 {
            let kept =
                filter_sort_channel_items(vec![unknown.clone(), zero.clone()], "", bucket, 0);
            assert_eq!(
                kept.len(),
                2,
                "bucket {bucket} must keep rows without a known runtime"
            );
        }
    }

    #[test]
    fn channel_filter_sort_modes() {
        let v1 = TvItem {
            id: "1".into(),
            title: "Alpha Video".into(),
            runtime_ticks: Some(2 * 60 * 10_000_000), // 2 mins -> short (1..=14)
            ..Default::default()
        };
        let v2 = TvItem {
            id: "2".into(),
            title: "Beta Long Movie".into(),
            runtime_ticks: Some(60 * 60 * 10_000_000), // 60 mins -> medium (15..=60)
            ..Default::default()
        };
        let v3 = TvItem {
            id: "3".into(),
            title: "Gamma Clip".into(),
            runtime_ticks: Some(10 * 60 * 10_000_000), // 10 mins -> short (1..=14)
            ..Default::default()
        };

        let items = vec![v1.clone(), v2.clone(), v3.clone()];

        // Filter by duration: short (1..=14m) -> v1 (2m) and v3 (10m)
        let filtered_short = filter_sort_channel_items(items.clone(), "", 1, 0);
        assert_eq!(filtered_short.len(), 2);
        assert!(filtered_short.iter().any(|i| i.id == "1"));
        assert!(filtered_short.iter().any(|i| i.id == "3"));

        // Sort by longest -> v2 (60m), v3 (10m), v1 (2m)
        let sorted_longest = filter_sort_channel_items(items.clone(), "", 0, 1);
        assert_eq!(sorted_longest[0].id, "2");
        assert_eq!(sorted_longest[1].id, "3");
        assert_eq!(sorted_longest[2].id, "1");

        // Search query filter
        let searched = filter_sort_channel_items(items.clone(), "Long", 0, 0);
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].id, "2");
    }
}
