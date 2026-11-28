use crate::MainWindow;
use crate::context::AppContext;
use adult_hub_client::{ResolverClient, ResolverError, TvItem};
use adult_hub_storage::LocalStore;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

mod cache;
mod category;
mod pagination;
mod search;

use cache::ChannelCacheEntry;
use category::{
    install_channel_category_handlers, install_channel_initial_load, install_channel_sort_handlers,
    install_channel_switch_handler,
};
use pagination::install_channel_browse_handlers;
use search::install_channel_search_handler;

/// Channel handlers share one offset cursor, one generation counter and one
/// filtered cache, so they are installed from a single bundle.
#[derive(Clone)]
pub(super) struct ChannelHandlerState {
    pub(super) local_store: Arc<LocalStore>,
    pub(super) credential_store: Arc<adult_hub_storage::CredentialStore>,
    pub(super) resolver: Arc<ResolverClient>,
    pub(super) cached_catalog: Arc<Mutex<Vec<TvItem>>>,
    pub(super) current_channel_id: Arc<Mutex<String>>,
    pub(super) channel_generation: Arc<AtomicU64>,
    pub(super) category_ids: Arc<Mutex<HashMap<String, String>>>,
    pub(super) channel_offset_id: Arc<Mutex<Option<i64>>>,
    pub(super) channel_items_cache: Arc<Mutex<Vec<TvItem>>>,
    pub(super) channel_cache_map: Arc<Mutex<HashMap<String, ChannelCacheEntry>>>,
    pub(super) channel_sort_mode: Arc<Mutex<u8>>,
    pub(super) channel_duration_filter: Arc<Mutex<u8>>,
    pub(super) saved_sort_mode: u8,
}

impl ChannelHandlerState {
    pub(super) fn new(ctx: &AppContext) -> Self {
        let saved_sort_mode = match ctx
            .local_store
            .get_setting("channel_sort_mode")
            .ok()
            .flatten()
            .as_deref()
        {
            Some("longest") => 1,
            Some("shortest") => 2,
            _ => 0,
        };
        Self {
            local_store: ctx.local_store.clone(),
            credential_store: ctx.credential_store.clone(),
            resolver: ctx.resolver.clone(),
            cached_catalog: ctx.catalog.cached_catalog.clone(),
            current_channel_id: Arc::new(Mutex::new(String::new())),
            channel_generation: Arc::new(AtomicU64::new(0)),
            category_ids: Arc::new(Mutex::new(HashMap::<String, String>::new())),
            channel_offset_id: Arc::new(Mutex::new(None::<i64>)),
            channel_items_cache: ctx.catalog.channel_catalog.clone(),
            channel_cache_map: Arc::new(Mutex::new(HashMap::<String, ChannelCacheEntry>::new())),
            channel_sort_mode: Arc::new(Mutex::new(saved_sort_mode)),
            channel_duration_filter: Arc::new(Mutex::new(0u8)),
            saved_sort_mode,
        }
    }
}

fn resolver_error_summary(error: &ResolverError) -> String {
    match error {
        ResolverError::Http(error) if error.is_timeout() => "request timed out".into(),
        ResolverError::Http(error) if error.is_connect() => "could not reach the Resolver".into(),
        ResolverError::Http(error) => error
            .status()
            .map(|status| format!("Resolver returned HTTP {}", status.as_u16()))
            .unwrap_or_else(|| "network request failed".into()),
        ResolverError::Serialization(_) => "Resolver returned an invalid response".into(),
        ResolverError::Auth(code) => format!("Resolver rejected authorization (HTTP {code})"),
        ResolverError::NotFound => "Resolver endpoint was not found (HTTP 404)".into(),
        ResolverError::Conflict => "Resolver could not complete the request (HTTP 409)".into(),
        ResolverError::Status(code, _) => format!("Resolver returned HTTP {code}"),
        ResolverError::Api(_) => "Resolver rejected the request".into(),
    }
}

fn resolver_error_kind(error: &ResolverError) -> &'static str {
    match error {
        ResolverError::Auth(403) | ResolverError::Status(403, _) => "access-denied",
        ResolverError::Http(error)
            if error.status().is_some_and(|status| status.as_u16() == 403) =>
        {
            "access-denied"
        }
        ResolverError::Http(error) if error.is_timeout() || error.is_connect() => "offline",
        _ => "error",
    }
}

pub fn install_stage8_handlers(ui: &MainWindow, ctx: &AppContext) {
    let state = ChannelHandlerState::new(ctx);
    ui.set_channel_sort_mode(state.saved_sort_mode as i32);
    ui.set_channel_duration_filter(0);

    install_channel_category_handlers(ui, &state);
    install_channel_switch_handler(ui, &state);
    install_channel_sort_handlers(ui, &state);
    install_channel_browse_handlers(ui, &state);
    install_channel_search_handler(ui, &state);
    install_channel_initial_load(ui, &state);
}
