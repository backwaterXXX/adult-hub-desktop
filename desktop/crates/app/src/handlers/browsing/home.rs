use crate::catalog::tv_item_to_card_for_server;
use crate::{
    HomeCategoryOption, HomeCategoryShelfData, HomeDiscoveryShelfData, MainWindow, VideoCardData,
};
use adult_hub_client::TvItem;
use adult_hub_storage::LocalStore;
use slint::ComponentHandle;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub(super) fn set_home_shelves(ui: &MainWindow, shelves: &[Vec<VideoCardData>]) {
    let to_model = |items: &[VideoCardData]| Rc::new(slint::VecModel::from(items.to_vec())).into();
    ui.set_home_resume_items(to_model(
        shelves.first().map(Vec::as_slice).unwrap_or_default(),
    ));
    ui.set_home_history_items(to_model(
        shelves.get(1).map(Vec::as_slice).unwrap_or_default(),
    ));
    ui.set_home_latest_items(to_model(
        shelves.get(2).map(Vec::as_slice).unwrap_or_default(),
    ));
    ui.set_home_random_items(to_model(
        shelves.get(3).map(Vec::as_slice).unwrap_or_default(),
    ));
    ui.set_home_performer_items(to_model(
        shelves.get(4).map(Vec::as_slice).unwrap_or_default(),
    ));
}

/// One curated row as persisted on disk.
///
/// The action spec is stored as it is shown, so a restored row opens the same
/// list without needing a discovery response first.
#[derive(serde::Serialize, serde::Deserialize, Clone, Default, Debug)]
pub struct PersistedDiscoveryRow {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub items: Vec<TvItem>,
    pub action_spec: String,
}

/// Which account a persisted Home cache belongs to.
///
/// The user name is part of the identity on purpose: two accounts on the same
/// server must not inherit each other's shelves. No token is stored here, and
/// nothing in this file is logged with credentials.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CacheOwner {
    pub server_url: String,
    pub username: String,
}

impl CacheOwner {
    pub fn new(server_url: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            server_url: server_url.into(),
            username: username.into(),
        }
    }
}

/// Where the last painted Home is kept between runs.
pub(crate) const HOME_SHELVES_CACHE_SETTING: &str = "home_shelves_cache_v1";

#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
pub struct PersistedHomeCache {
    pub all_items: Vec<TvItem>,
    pub shelves: Vec<Vec<TvItem>>,
    pub category_shelves: Vec<(String, Vec<TvItem>, String)>,
    /// Curated rows. Older caches do not have them, and an empty list is valid.
    #[serde(default)]
    pub discovery_rows: Vec<PersistedDiscoveryRow>,
    /// Absent in files written before ownership was recorded. Such a cache is
    /// rejected on restore instead of being shown to whoever is signed in now.
    #[serde(default)]
    pub owner: Option<CacheOwner>,
}

impl PersistedHomeCache {
    /// True when this cache was written by exactly this session.
    ///
    /// A cache without an owner is not accepted: it cannot be attributed, and
    /// showing it to whoever signs in next is the bug this guards against.
    pub fn belongs_to(&self, owner: &CacheOwner) -> bool {
        self.owner.as_ref() == Some(owner)
    }

    /// True when the cache holds nothing worth painting.
    pub fn is_empty(&self) -> bool {
        self.shelves.iter().all(|shelf| shelf.is_empty())
            && self.category_shelves.is_empty()
            && self.discovery_rows.is_empty()
    }
}

/// Publishes the curated rows below the home shelves.
pub(super) fn set_home_discovery_shelves(ui: &MainWindow, rows: Vec<HomeDiscoveryShelfData>) {
    ui.set_home_discovery_shelves(Rc::new(slint::VecModel::from(rows)).into());
}

/// Reads the persisted Home cache for `owner`, dropping it when it is foreign.
///
/// A cache written by another server or another account is not just ignored, it
/// is deleted: it can never be shown to the session that is signed in now, and
/// leaving it behind keeps a stale copy of someone's shelves on disk. A cache
/// with no recorded owner cannot be attributed at all and is treated the same.
pub fn load_saved_home_cache(
    local_store: &LocalStore,
    owner: &CacheOwner,
) -> Option<PersistedHomeCache> {
    let Ok(Some(json)) = local_store.get_setting(HOME_SHELVES_CACHE_SETTING) else {
        return None;
    };
    let Ok(cache) = serde_json::from_str::<PersistedHomeCache>(&json) else {
        return None;
    };
    if !cache.belongs_to(owner) {
        log::info!("Discarding the home shelf cache: it was written by another session");
        if let Err(err) = local_store.remove_setting(HOME_SHELVES_CACHE_SETTING) {
            log::warn!("Could not remove a foreign home shelf cache: {err}");
        }
        return None;
    }
    if cache.is_empty() {
        return None;
    }
    Some(cache)
}

/// Paints Home from the cache written by an earlier refresh.
///
/// The cache is only used when it was written by the same server *and* the same
/// account: a signed-out or switched account must never see the shelves of the
/// previous one, and a file with no recorded owner cannot be attributed at all.
pub fn restore_saved_home_data(
    ui: &MainWindow,
    local_store: &LocalStore,
    server_url: &str,
    username: &str,
    home_catalog: &Arc<Mutex<Vec<TvItem>>>,
) -> bool {
    let Some(cache) = load_saved_home_cache(local_store, &CacheOwner::new(server_url, username))
    else {
        return false;
    };

    *home_catalog
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = cache.all_items;

    let shelves = cache
        .shelves
        .iter()
        .map(|items| {
            items
                .iter()
                .map(|item| tv_item_to_card_for_server(item, server_url))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    set_home_shelves(ui, &shelves);

    let ui_category_shelves = cache
        .category_shelves
        .into_iter()
        .map(|(name, items, error_message)| {
            let cards = items
                .iter()
                .map(|item| tv_item_to_card_for_server(item, server_url))
                .collect::<Vec<_>>();
            HomeCategoryShelfData {
                name: name.into(),
                items: Rc::new(slint::VecModel::from(cards)).into(),
                error_message: error_message.into(),
            }
        })
        .collect::<Vec<_>>();
    ui.set_home_category_shelves(Rc::new(slint::VecModel::from(ui_category_shelves)).into());

    let rows = cache
        .discovery_rows
        .into_iter()
        .filter(|row| !row.items.is_empty())
        .map(|row| HomeDiscoveryShelfData {
            id: row.id.into(),
            kind: row.kind.into(),
            title: row.title.into(),
            items: Rc::new(slint::VecModel::from(
                row.items
                    .iter()
                    .map(|item| tv_item_to_card_for_server(item, server_url))
                    .collect::<Vec<_>>(),
            ))
            .into(),
            action_label: "See all".into(),
            action_spec: row.action_spec.into(),
            error_message: "".into(),
        })
        .collect::<Vec<_>>();
    set_home_discovery_shelves(ui, rows);
    crate::catalog::refresh_home_thumbnails_async(ui.as_weak(), None);
    true
}

pub(super) fn set_home_category_options(
    ui: &MainWindow,
    categories: &[TvItem],
    selected: &[String],
) {
    let options = categories
        .iter()
        .map(|category| HomeCategoryOption {
            id: category.id.clone().into(),
            name: category.title.clone().into(),
            selected: selected.iter().any(|id| id == &category.id),
        })
        .collect::<Vec<_>>();
    ui.set_home_category_options(Rc::new(slint::VecModel::from(options)).into());
}

pub(super) fn resolve_home_category_ids(
    categories: &[TvItem],
    local_store: &LocalStore,
) -> Vec<String> {
    let saved = local_store.get_home_categories().ok().flatten();
    let available = categories
        .iter()
        .map(|category| category.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let selected = match saved.as_ref() {
        Some(saved) if saved.is_empty() => Vec::new(),
        Some(saved) => {
            let valid = saved
                .iter()
                .filter(|id| available.contains(id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if valid.is_empty() {
                categories
                    .iter()
                    .take(2)
                    .map(|category| category.id.clone())
                    .collect()
            } else {
                valid
            }
        }
        None => categories
            .iter()
            .take(2)
            .map(|category| category.id.clone())
            .collect(),
    };
    if saved.as_ref() != Some(&selected) && !categories.is_empty() {
        let _ = local_store.set_home_categories(Some(&selected));
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use adult_hub_storage::LocalStore;

    fn store() -> LocalStore {
        LocalStore::open_in_memory().expect("in-memory settings store")
    }

    fn item(id: &str) -> TvItem {
        TvItem {
            id: id.into(),
            title: id.into(),
            ..Default::default()
        }
    }

    fn cache(owner: Option<CacheOwner>, id: &str) -> PersistedHomeCache {
        PersistedHomeCache {
            all_items: vec![item(id)],
            shelves: vec![vec![item(id)]],
            category_shelves: Vec::new(),
            discovery_rows: Vec::new(),
            owner,
        }
    }

    fn write(store: &LocalStore, cache: &PersistedHomeCache) {
        let json = serde_json::to_string(cache).expect("serialize cache");
        store
            .set_setting(HOME_SHELVES_CACHE_SETTING, &json)
            .expect("write cache");
    }

    fn alice() -> CacheOwner {
        CacheOwner::new("https://hub.example", "alice")
    }

    fn bob() -> CacheOwner {
        CacheOwner::new("https://hub.example", "bob")
    }

    #[test]
    fn a_cache_from_the_signed_in_session_is_used() {
        let store = store();
        write(&store, &cache(Some(alice()), "alice-1"));

        let loaded = load_saved_home_cache(&store, &alice()).expect("alice's own cache");
        assert_eq!(loaded.shelves[0][0].id, "alice-1");
    }

    #[test]
    fn a_cache_from_another_account_is_rejected_and_removed() {
        let store = store();
        write(&store, &cache(Some(alice()), "alice-1"));

        // Bob signs in on the same server: Alice's shelves are not his to see.
        assert!(load_saved_home_cache(&store, &bob()).is_none());
        // And they are gone, so nothing can pick them up by accident later.
        assert!(
            store
                .get_setting(HOME_SHELVES_CACHE_SETTING)
                .expect("read setting")
                .is_none(),
            "a foreign cache must not be left on disk"
        );
    }

    #[test]
    fn a_cache_from_another_server_is_rejected() {
        let store = store();
        write(&store, &cache(Some(alice()), "alice-1"));

        let other_server = CacheOwner::new("https://other.example", "alice");
        assert!(load_saved_home_cache(&store, &other_server).is_none());
    }

    #[test]
    fn a_cache_without_an_owner_is_rejected() {
        let store = store();
        // A file written before ownership was recorded cannot be attributed to
        // anyone, so it is not shown to whoever signs in now.
        write(&store, &cache(None, "unknown-1"));

        assert!(load_saved_home_cache(&store, &alice()).is_none());
        assert!(
            store
                .get_setting(HOME_SHELVES_CACHE_SETTING)
                .expect("read setting")
                .is_none()
        );
    }

    #[test]
    fn an_empty_cache_of_the_same_session_is_kept_but_not_painted() {
        let store = store();
        let mut empty = cache(Some(alice()), "unused");
        empty.all_items.clear();
        empty.shelves = vec![Vec::new(); 5];
        write(&store, &empty);

        assert!(load_saved_home_cache(&store, &alice()).is_none());
        assert!(
            store
                .get_setting(HOME_SHELVES_CACHE_SETTING)
                .expect("read setting")
                .is_some(),
            "an empty cache of the right session is harmless and may stay"
        );
    }
}
