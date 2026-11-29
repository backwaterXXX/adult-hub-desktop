//! In-flight request deduplication guard.

use std::sync::{Arc, RwLock};

/// Thread-safe in-flight deduplication guard for asynchronous operations keyed by item ID.
///
/// Prevents concurrent out-of-order requests or double-click races for the same resource.
#[derive(Debug, Default, Clone)]
pub struct InFlightGuard {
    in_flight: Arc<RwLock<std::collections::HashSet<String>>>,
}

/// Active lease on an in-flight key that automatically releases on drop.
pub struct InFlightSlot {
    in_flight: Arc<RwLock<std::collections::HashSet<String>>>,
    key: String,
}

impl Drop for InFlightSlot {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.write() {
            set.remove(&self.key);
        }
    }
}

impl InFlightGuard {
    pub fn new() -> Self {
        Self {
            in_flight: Arc::new(RwLock::new(std::collections::HashSet::new())),
        }
    }

    /// Attempts to acquire an in-flight slot for `key`.
    /// Returns `Some(InFlightSlot)` if no request is currently in flight for `key`,
    /// or `None` if an operation for `key` is already in flight.
    pub fn acquire(&self, key: &str) -> Option<InFlightSlot> {
        let mut set = self
            .in_flight
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if set.insert(key.to_string()) {
            Some(InFlightSlot {
                in_flight: self.in_flight.clone(),
                key: key.to_string(),
            })
        } else {
            None
        }
    }

    /// Checks whether an operation is currently in flight for `key`.
    pub fn is_in_flight(&self, key: &str) -> bool {
        let set = self
            .in_flight
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set.contains(key)
    }
}

// ---------------------------------------------------------------------------
// Unit & Integration Tests
// ---------------------------------------------------------------------------
