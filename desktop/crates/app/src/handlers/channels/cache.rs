//! Channel cache: the per-channel page cache the browse and paging paths fill.
use adult_hub_client::TvItem;

#[derive(Clone, Default)]
pub(crate) struct ChannelCacheEntry {
    pub(super) items: Vec<TvItem>,
    pub(super) next_offset: Option<i64>,
    pub(super) has_more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn channel_cache_and_currency_invalidation() {
        let cache = Arc::new(Mutex::new(HashMap::<String, ChannelCacheEntry>::new()));
        let current_channel_id = Arc::new(Mutex::new(String::new()));
        let channel_generation = Arc::new(AtomicUsize::new(0));

        // Initial state: empty channel picker
        assert_eq!(
            *current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            ""
        );

        // User selects "channel-1" (request 1)
        let req1 = channel_generation.fetch_add(1, Ordering::SeqCst) + 1;
        *current_channel_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = "channel-1".to_string();

        let item1 = TvItem {
            id: "v1".into(),
            title: "Video 1".into(),
            ..Default::default()
        };
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                "channel-1".to_string(),
                ChannelCacheEntry {
                    items: vec![item1.clone()],
                    next_offset: Some(10),
                    has_more: true,
                },
            );

        // User quickly switches to "channel-2" (request 2) before background thread for channel-1 completes
        let req2 = channel_generation.fetch_add(1, Ordering::SeqCst) + 1;
        *current_channel_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = "channel-2".to_string();

        // Background thread for request 1 tries to update UI with channel-1
        let is_valid_req1 = channel_generation.load(Ordering::SeqCst) == req1
            && *current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                == "channel-1";
        assert!(!is_valid_req1, "Stale request 1 must be rejected");

        // Background thread for request 2 checks currency
        let is_valid_req2 = channel_generation.load(Ordering::SeqCst) == req2
            && *current_channel_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                == "channel-2";
        assert!(is_valid_req2, "Current request 2 must be accepted");

        // Switching back to channel-1 hits cache instantly
        let cached = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get("channel-1")
            .cloned();
        assert!(cached.is_some());
        let cached_entry = cached.unwrap();
        assert_eq!(cached_entry.items.len(), 1);
        assert_eq!(cached_entry.items[0].id, "v1");
        assert_eq!(cached_entry.next_offset, Some(10));
        assert!(cached_entry.has_more);
    }
}
