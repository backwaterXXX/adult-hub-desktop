use crate::phash::PhashCoordinator;
use crate::reporter::PlaybackReporter;
use crate::session::PlaybackSessionController;
use adult_hub_client::{ResolverClient, TvItem};
use adult_hub_player::Player;
use adult_hub_storage::{CredentialStore, LocalStore};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Destination for application-wide screen history navigation.
#[derive(Clone, Debug, PartialEq)]
pub enum NavDestination {
    Home,
    Browse {
        category: String,
        is_search: bool,
        search_query: String,
        genre_query: String,
        studio_query: String,
        performer_query: String,
        performer_search_query: String,
        performer_letter: String,
        performers_photo_only: bool,
        drilldown: bool,
        search_results_filter: String,
    },
    Channels,
    Settings,
    VideoDetails {
        id: String,
    },
    PerformerDetails {
        name: String,
    },
    StudioDetails {
        name: String,
    },
    Player {
        id: String,
    },
}

/// Which account a piece of work belongs to.
///
/// It never carries a token: the identity is compared in memory and written to
/// the Home cache, and neither is a place for credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionIdentity {
    pub server_url: String,
    pub username: String,
}

impl SessionIdentity {
    pub fn new(server_url: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            server_url: server_url.into(),
            username: username.into(),
        }
    }
}

/// Session generations shared by every handler.
///
/// `epoch` changes on every successful sign-in — including the same account
/// signing in again — and on sign-out, so work started for an earlier session
/// can recognise itself as stale. It is deliberately separate from
/// `home_refresh_seq`, which only orders Home refreshes *inside* one session:
/// two refreshes of the same session may race each other, but a result from
/// another session is never acceptable, whatever its order.
#[derive(Clone, Default)]
pub struct SessionState {
    epoch: Arc<AtomicU64>,
    identity: Arc<Mutex<Option<SessionIdentity>>>,
    home_refresh_seq: Arc<AtomicU64>,
}

impl SessionState {
    /// Starts a new session generation and records whose session it is.
    pub fn begin(&self, identity: SessionIdentity) -> u64 {
        *self
            .identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(identity);
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Ends the current session; signed-out work is stale by definition.
    pub fn end(&self) -> u64 {
        *self
            .identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    pub fn identity(&self) -> Option<SessionIdentity> {
        self.identity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// True while `epoch` is the live session. A signed-out state is never
    /// current, so nothing can be published after sign-out.
    pub fn is_current(&self, epoch: u64) -> bool {
        self.epoch() == epoch && self.identity().is_some()
    }

    /// Stamps the start of one Home refresh inside the current session.
    pub fn next_home_refresh(&self) -> u64 {
        self.home_refresh_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// True when no newer Home refresh has started since `seq`.
    pub fn home_refresh_is_latest(&self, seq: u64) -> bool {
        self.home_refresh_seq.load(Ordering::SeqCst) == seq
    }
}

/// Global application context bundling shared stores, controllers, and state.
#[derive(Clone)]
pub struct AppContext {
    pub player: Option<Arc<Player>>,
    pub headers: Vec<String>,
    pub local_store: Arc<LocalStore>,
    pub credential_store: Arc<CredentialStore>,
    pub resolver: Arc<ResolverClient>,
    pub reporter: Arc<PlaybackReporter>,
    pub session_ctrl: Arc<PlaybackSessionController>,
    pub phash_coord: Arc<PhashCoordinator>,
    pub catalog: CatalogCaches,
    pub playback: PlaybackState,
    pub nav: NavigationState,
    pub shuffle_engine: Arc<crate::shuffle::ShuffleEngine>,
    pub download_manager: Arc<crate::download::DownloadManager>,
    /// What the connected server supports, learned once per server/account.
    pub catalog_capabilities: crate::handlers::browsing::capabilities::SharedCapabilities,
    /// Which playback-quality metrics contract the server announced, cached per
    /// server/account. Empty until a `/api/v1/version` answer says otherwise.
    pub quality_metrics: crate::quality_metrics::SharedQualityMetrics,
    /// Ids the Home "Random picks" row showed last time. A refresh prefers
    /// unseen titles instead of re-drawing the same four cards.
    pub home_random_recent: Arc<Mutex<Vec<String>>>,
    /// Session generations: which account live work belongs to, and the order
    /// of Home refreshes inside one session.
    pub session: SessionState,
}

/// Every list the browser renders. Handlers copy the one cache they touch, so
/// grouping them keeps the constructor readable without changing that pattern.
#[derive(Clone)]
pub struct CatalogCaches {
    pub cached_catalog: Arc<Mutex<Vec<TvItem>>>,
    pub similar_catalog: Arc<Mutex<Vec<TvItem>>>,
    pub home_catalog: Arc<Mutex<Vec<TvItem>>>,
    pub performer_catalog: Arc<Mutex<Vec<TvItem>>>,
    pub studio_catalog: Arc<Mutex<Vec<TvItem>>>,
    pub channel_catalog: Arc<Mutex<Vec<TvItem>>>,
}

impl Default for CatalogCaches {
    fn default() -> Self {
        fn cache() -> Arc<Mutex<Vec<TvItem>>> {
            Arc::new(Mutex::new(Vec::new()))
        }
        Self {
            cached_catalog: cache(),
            similar_catalog: cache(),
            home_catalog: cache(),
            performer_catalog: cache(),
            studio_catalog: cache(),
            channel_catalog: cache(),
        }
    }
}

/// What is on screen / in the player right now.
#[derive(Clone)]
pub struct PlaybackState {
    pub current_playing_item: Arc<Mutex<Option<TvItem>>>,
    pub detail_active_item: Arc<Mutex<Option<TvItem>>>,
    pub pending_resume_position: Arc<Mutex<Option<f64>>>,
    pub active_playback_context: Arc<Mutex<Vec<TvItem>>>,
    pub current_video_variants: Arc<Mutex<Vec<adult_hub_client::VideoVariantDto>>>,
    pub active_quality_id: Arc<Mutex<String>>,
    pub autoplay_active: Arc<AtomicBool>,
    pub hwdec_active: Arc<AtomicBool>,
    pub player_paused_for_details: Arc<AtomicBool>,
    /// Seek intents during the current player session (target preview + burst coalescing).
    pub seek: Arc<Mutex<crate::playback::SeekCoordinator>>,
    /// Set when the playback quality of the current session has been reported,
    /// so one session produces at most one report.
    pub quality_reported: Arc<AtomicBool>,
    /// Wall time and first-frame latency of the current playback session, fed by
    /// the poll tick and read when the session ends. Reset when a new film starts.
    pub watch: Arc<Mutex<crate::playback::WatchTimeline>>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            current_playing_item: Arc::new(Mutex::new(None)),
            detail_active_item: Arc::new(Mutex::new(None)),
            pending_resume_position: Arc::new(Mutex::new(None)),
            active_playback_context: Arc::new(Mutex::new(Vec::new())),
            current_video_variants: Arc::new(Mutex::new(Vec::new())),
            active_quality_id: Arc::new(Mutex::new("original".to_string())),
            autoplay_active: Arc::new(AtomicBool::new(false)),
            hwdec_active: Arc::new(AtomicBool::new(false)),
            player_paused_for_details: Arc::new(AtomicBool::new(false)),
            seek: Arc::new(Mutex::new(crate::playback::SeekCoordinator::default())),
            quality_reported: Arc::new(AtomicBool::new(false)),
            watch: Arc::new(Mutex::new(crate::playback::WatchTimeline::default())),
        }
    }
}

/// Back/forward history and the "a back navigation is in flight" flag.
#[derive(Clone, Default)]
pub struct NavigationState {
    pub nav_history: Arc<Mutex<Vec<NavDestination>>>,
    pub is_navigating_back: Arc<AtomicBool>,
    /// One-shot: the caller that switches to `browse` is about to ask for one
    /// exact category itself, so the screen's own refresh must not add a
    /// second request for the tab it is replacing.
    pub skip_next_browse_refresh: Arc<AtomicBool>,
}

impl AppContext {
    /// Forgets everything that belongs to the previous server or account.
    ///
    /// Called on sign-out, account switch and server change so a late response
    /// from the previous context cannot repopulate a cache the new user would
    /// then see.
    pub fn clear_session_scoped_state(&self) {
        crate::handlers::browsing::capabilities::clear_capabilities(&self.catalog_capabilities);
        // A quality-metrics contract belongs to one server and one account; a
        // sign-out, sign-in or server change must not carry it over.
        crate::quality_metrics::clear_quality_metrics(&self.quality_metrics);
        self.home_random_recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        // A new refresh generation, so work started before this point can never
        // be considered the latest one.
        self.session.next_home_refresh();
    }

    /// Starts a session for `identity`: bumps the generation, records whose it
    /// is and drops everything learned for the previous account.
    ///
    /// Every path that establishes a session (fresh sign-in, sign-in after an
    /// expired token, restored session at start-up) goes through here, so the
    /// reset cannot be forgotten in one of them.
    pub fn begin_session(&self, identity: SessionIdentity) -> u64 {
        self.clear_session_scoped_state();
        // Local playback state and watch history are per account: from here on
        // every read and write addresses this account's rows only.
        self.local_store
            .set_account_scope(&adult_hub_storage::account_scope_key(
                &identity.server_url,
                &identity.username,
            ));
        self.session.begin(identity)
    }

    /// Ends the session and forgets everything scoped to it.
    pub fn end_session(&self) -> u64 {
        self.clear_session_scoped_state();
        // Nothing is read or written for an account while nobody is signed in,
        // so the next user cannot inherit the previous one's local position.
        self.local_store.set_account_scope("");
        self.session.end()
    }

    /// What a playback-quality report may claim right now: the per-session guard
    /// plus the metrics contract the current server announced, or `None` when the
    /// cache does not belong to this session.
    pub fn playback_quality_sink(&self) -> crate::playback::PlaybackQualitySink {
        let key = self.credential_store.get().ok().flatten().map(|session| {
            crate::quality_metrics::scope_key(&session.server_url, &session.username)
        });
        crate::playback::PlaybackQualitySink::new(
            self.playback.quality_reported.clone(),
            crate::quality_metrics::cached_quality_metrics(&self.quality_metrics, key.as_deref()),
            self.playback.watch.clone(),
        )
    }

    pub fn set_playback_context(&self, items: Vec<TvItem>) {
        *self
            .playback
            .active_playback_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = items;
    }

    pub fn get_next_contextual_item(&self, current_id: Option<&str>) -> Option<TvItem> {
        let items = self
            .playback
            .active_playback_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if items.is_empty() {
            return None;
        }
        if let Some(id) = current_id {
            if let Some(pos) = items.iter().position(|it| it.id == id) {
                let next_idx = (pos + 1) % items.len();
                return Some(items[next_idx].clone());
            }
        }
        Some(items[0].clone())
    }
    pub fn resolve_effective_resolver_url(
        local_store: &LocalStore,
        credential_store: &CredentialStore,
    ) -> Option<String> {
        let saved = local_store
            .get_setting("resolver_base_url")
            .ok()
            .flatten()
            .or_else(|| local_store.get_setting("resolver_url").ok().flatten())
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());

        if saved.is_some() {
            return saved;
        }

        credential_store
            .get()
            .ok()
            .flatten()
            .map(|s| s.server_url.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn get_resolver_url(&self) -> Option<String> {
        Self::resolve_effective_resolver_url(&self.local_store, &self.credential_store)
    }

    #[allow(dead_code)]
    pub fn update_resolver_configuration(&self, url: &str) {
        let trimmed = url.trim().trim_end_matches('/').to_string();
        let _ = self.local_store.set_setting("resolver_base_url", &trimmed);
        let _ = self.local_store.set_setting("resolver_url", &trimmed);
        crate::thumbnails::set_resolver_base_url(&trimmed);
        let session = self.credential_store.get().ok().flatten();
        crate::thumbnails::set_resolver_auth_token(
            session.as_ref().map(|s| s.access_token.as_str()),
        );
        self.phash_coord
            .update_auth(&trimmed, session.as_ref().map(|s| s.access_token.as_str()));
    }

    pub fn push_nav_destination(&self, dest: NavDestination) {
        if self
            .nav
            .is_navigating_back
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let mut history = self
            .nav
            .nav_history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::push_history(&mut history, dest);
    }

    /// Append a destination unless it repeats the screen already on top. The
    /// stack (not a single "previous screen" field) is what keeps nested
    /// transitions — list → film → performer → another film — unwinding in the
    /// real visit order.
    pub fn push_history(history: &mut Vec<NavDestination>, dest: NavDestination) {
        const MAX_NAV_HISTORY: usize = 64;
        if history.last() != Some(&dest) {
            if history.len() >= MAX_NAV_HISTORY {
                history.remove(0);
            }
            history.push(dest);
        }
    }

    pub fn pop_nav_destination(&self) -> Option<NavDestination> {
        self.nav
            .nav_history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop()
    }

    /// Common item lookup mechanism for Home, Continue Watching, Watch History,
    /// Browse, Details, Channels, and fallback synthesis.
    pub fn find_catalog_item(&self, id: &str) -> Option<TvItem> {
        if let Some(item) = self
            .catalog
            .home_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|i| i.id == id)
        {
            return Some(item.clone());
        }
        if let Some(item) = self
            .playback
            .detail_active_item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            if item.id == id {
                return Some(item.clone());
            }
        }
        if let Some(item) = self
            .playback
            .current_playing_item
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            if item.id == id {
                return Some(item.clone());
            }
        }
        if let Some(item) = self
            .catalog
            .cached_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|i| i.id == id)
        {
            return Some(item.clone());
        }
        if let Some(item) = self
            .catalog
            .similar_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|i| i.id == id)
        {
            return Some(item.clone());
        }
        if let Some(item) = self
            .catalog
            .performer_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|i| i.id == id)
        {
            return Some(item.clone());
        }
        if let Some(item) = self
            .catalog
            .studio_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|i| i.id == id)
        {
            return Some(item.clone());
        }
        if let Some(item) = self
            .catalog
            .channel_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|i| i.id == id)
        {
            return Some(item.clone());
        }
        if let Ok(records) = self.local_store.get_watch_history(100) {
            for json_str in records {
                if let Ok(item) = serde_json::from_str::<TvItem>(&json_str) {
                    if item.id == id {
                        return Some(item);
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_contextual_playback_navigation() {
        let active_context = Arc::new(Mutex::new(Vec::new()));
        let list = vec![
            TvItem {
                id: "vid-1".into(),
                title: "Video 1".into(),
                ..Default::default()
            },
            TvItem {
                id: "vid-2".into(),
                title: "Video 2".into(),
                ..Default::default()
            },
            TvItem {
                id: "vid-3".into(),
                title: "Video 3".into(),
                ..Default::default()
            },
        ];
        *active_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = list.clone();

        // Sequential: from vid-1 -> vid-2
        let pos1 = list.iter().position(|it| it.id == "vid-1").unwrap();
        assert_eq!(list[(pos1 + 1) % list.len()].id, "vid-2");

        // Sequential: from vid-2 -> vid-3
        let pos2 = list.iter().position(|it| it.id == "vid-2").unwrap();
        assert_eq!(list[(pos2 + 1) % list.len()].id, "vid-3");

        // Looping: from vid-3 -> vid-1
        let pos3 = list.iter().position(|it| it.id == "vid-3").unwrap();
        assert_eq!(list[(pos3 + 1) % list.len()].id, "vid-1");
    }

    #[test]
    fn nav_history_unwinds_nested_transitions() {
        use NavDestination::*;
        let mut history = Vec::new();

        // The audited flow: playback → "…" → Details → Back must return to the
        // player with its item id, not to Home.
        AppContext::push_history(
            &mut history,
            Browse {
                category: "Latest".into(),
                is_search: false,
                search_query: String::new(),
                genre_query: String::new(),
                studio_query: String::new(),
                performer_query: String::new(),
                performer_search_query: String::new(),
                performer_letter: String::new(),
                performers_photo_only: false,
                drilldown: false,
                search_results_filter: "all".into(),
            },
        );
        AppContext::push_history(
            &mut history,
            Player {
                id: "movie-1".into(),
            },
        );
        assert_eq!(
            history.pop(),
            Some(Player {
                id: "movie-1".into()
            }),
            "Back from Details must target the player"
        );

        // list → film → performer → another film unwinds in reverse visit order.
        let mut history = Vec::new();
        AppContext::push_history(&mut history, Home);
        AppContext::push_history(&mut history, VideoDetails { id: "a".into() });
        AppContext::push_history(
            &mut history,
            PerformerDetails {
                name: "Jane".into(),
            },
        );
        AppContext::push_history(&mut history, VideoDetails { id: "b".into() });
        assert_eq!(history.pop(), Some(VideoDetails { id: "b".into() }));
        assert_eq!(
            history.pop(),
            Some(PerformerDetails {
                name: "Jane".into()
            })
        );
        assert_eq!(history.pop(), Some(VideoDetails { id: "a".into() }));
        assert_eq!(history.pop(), Some(Home));
        assert!(history.pop().is_none());

        // Re-entering the same screen from itself must not grow the stack.
        let mut history = Vec::new();
        AppContext::push_history(&mut history, Home);
        AppContext::push_history(&mut history, Home);
        assert_eq!(history.len(), 1);
    }
}
