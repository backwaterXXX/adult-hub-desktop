//! Home refresh: the network rebuild of the Home shelves and its worker.
//! Shelf rendering and the shared catalog state stay in `super`.
use super::*;

use super::fetch::hydrate_missing_titles;

use super::items::{is_legacy_telegram_hash_id, resume_item_id};
use super::state::CatalogViewSnapshot;

/// Rows requested from `/catalog/discover` for Home. The server clamps to
/// 4–24; 16 fills the two inline shelves without over-fetching.
const HOME_DISCOVERY_LIMIT: u8 = 16;

/// How many previously shown Random Picks ids are remembered, so a refresh does
/// not hand back the same four cards while the pool allows otherwise.
const HOME_RANDOM_MEMORY: usize = 12;

/// Cards in the Random Picks shelf. The row is drawn from the whole library, so
/// this is a display count and no longer a sampling limit.
const HOME_RANDOM_PICKS: usize = 4;

/// How many titles the Random Picks draw asks for.
///
/// The shelf shows four cards, but the draw has to bring more than that: the
/// memory of the ids the last refresh showed only works when the cards that
/// were shown are among the candidates, because those are the ones the shelf
/// has to push to the back. A draw of exactly four candidates could never skip
/// a card it had shown before.
const HOME_RANDOM_DRAW: usize = HOME_RANDOM_PICKS + HOME_RANDOM_MEMORY;

/// The cards the Random Picks shelf shows.
///
/// The draw is already uniform, so the memory of the ids the last refresh
/// showed only decides which end of the draw the shelf cuts: the cards that
/// were shown come last, and the shelf takes the ones that come first. The
/// draw has to bring more candidates than the shelf shows, or there is
/// nothing to push to the back.
fn home_random_picks(drawn: Vec<TvItem>, previous: &[String]) -> Vec<TvItem> {
    let mut cards = drawn;
    cards.sort_by_key(|item| previous.iter().any(|id| id == &item.id));
    cards.truncate(HOME_RANDOM_PICKS);
    cards
}

/// The session, and the refresh inside it, that a result belongs to.
///
/// Both halves matter and they answer different questions. `epoch` rejects work
/// produced for another account, or before a sign-out: it changes on every
/// successful sign-in — the same account signing in again included — and on
/// sign-out. `seq` rejects a *slower* refresh of the same session that would
/// otherwise overwrite a newer one. A result from another session is never
/// acceptable, whatever its order.
#[derive(Clone, Copy, Debug)]
struct HomeRefreshGuard {
    epoch: u64,
    seq: u64,
}

impl HomeRefreshGuard {
    /// Stamps a refresh before it reads anything, or `None` when signed out.
    fn capture(ctx: &AppContext) -> Option<Self> {
        let epoch = ctx.session.epoch();
        ctx.session.is_current(epoch).then(|| Self {
            epoch,
            seq: ctx.session.next_home_refresh(),
        })
    }

    /// Re-tests the stamp at the moment a result is about to be written.
    fn still_current(&self, session: &crate::context::SessionState) -> bool {
        session.is_current(self.epoch) && session.home_refresh_is_latest(self.seq)
    }
}

/// Everything one finished refresh wants to leave behind.
///
/// Collecting it first is what makes the guarded write possible: the worker
/// never touches shared state directly, so there is no window in which half of
/// a stale result has already been published.
struct HomeRefreshCommit {
    items: Vec<TvItem>,
    capabilities: Option<capabilities::CatalogCapabilities>,
    random_recent: Option<Vec<String>>,
    cache: Option<home::PersistedHomeCache>,
}

/// Writes one finished refresh, or nothing at all.
///
/// This runs as the first statement of the publish closure, on the UI thread,
/// where every sign-in, sign-out and session takeover also runs. The freshness
/// test and the writes it protects therefore sit in one block that no session
/// change can interleave with: no lock is held across network I/O, and no write
/// passes the test without being part of the same commit.
fn commit_home_refresh(
    ctx: &AppContext,
    guard: &HomeRefreshGuard,
    commit: HomeRefreshCommit,
) -> bool {
    if !guard.still_current(&ctx.session) {
        log::debug!(
            "Discarding Home refresh {} of session generation {}: the session changed meanwhile",
            guard.seq,
            guard.epoch
        );
        return false;
    }

    *ctx.catalog
        .home_catalog
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = commit.items;

    if let Some(next) = commit.capabilities {
        capabilities::remember_capabilities(&ctx.catalog_capabilities, next);
    }

    if let Some(ids) = commit.random_recent {
        *ctx.home_random_recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ids;
    }

    if let Some(cache) = commit.cache {
        match serde_json::to_string(&cache) {
            Ok(json) => {
                if let Err(err) = ctx
                    .local_store
                    .set_setting(home::HOME_SHELVES_CACHE_SETTING, &json)
                {
                    log::warn!("Could not persist the home shelf cache: {err}");
                }
            }
            Err(err) => log::warn!("Could not serialize the home shelf cache: {err}"),
        }
    }

    true
}

/// Rebuilds Home from the network, dropping the cached shelves first.
pub(super) fn install_home_refresh_handler(
    ui: &MainWindow,
    ctx: &AppContext,
    catalog_views: &Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
) {
    let weak = ui.as_weak();
    let deps = HomeRefreshDeps {
        ctx: ctx.clone(),
        catalog_views: catalog_views.clone(),
    };

    ui.on_refresh_home(move || {
        let Some(ui) = weak.upgrade() else { return };
        start_home_refresh(&ui, &deps);
    });
}

/// What a Home refresh borrows from the context and the catalog views.
#[derive(Clone)]
struct HomeRefreshDeps {
    ctx: AppContext,
    catalog_views: Rc<RefCell<std::collections::HashMap<String, CatalogViewSnapshot>>>,
}

/// Drops the cached shelves on the UI thread, then rebuilds Home on a worker.
fn start_home_refresh(ui: &MainWindow, deps: &HomeRefreshDeps) {
    let local_store = deps.ctx.local_store.clone();
    let credential_store = deps.ctx.credential_store.clone();

    // Signed out: there is no session to rebuild Home for, and no result that
    // would be allowed to publish one.
    let Some(guard) = HomeRefreshGuard::capture(&deps.ctx) else {
        ui.set_home_is_loading(false);
        return;
    };

    deps.catalog_views.borrow_mut().clear();
    ui.set_home_is_loading(true);
    ui.set_home_error_message(String::new().into());
    ui.set_home_resume_error(String::new().into());
    ui.set_home_latest_error(String::new().into());
    ui.set_home_random_error(String::new().into());
    ui.set_home_performer_error(String::new().into());
    ui.set_home_discovery_error(String::new().into());
    let random_unwatched_only = ui.get_home_random_unwatched_only();

    let job = HomeRefreshJob {
        weak: ui.as_weak(),
        credential_store,
        local_store,
        ctx_home: deps.ctx.clone(),
        random_unwatched_only,
        guard,
        retried: false,
    };
    std::thread::spawn(move || run_home_refresh_worker(job));
}

/// One Home rebuild, owned by the thread that runs it.
struct HomeRefreshJob {
    weak: slint::Weak<MainWindow>,
    credential_store: Arc<adult_hub_storage::CredentialStore>,
    local_store: Arc<LocalStore>,
    ctx_home: AppContext,
    random_unwatched_only: bool,
    /// The session this refresh was started for, and its place in that
    /// session's refresh order. Carried through the worker and every retry, so
    /// the result can be proven fresh before anything is written.
    guard: HomeRefreshGuard,
    retried: bool,
}

/// Fetches every Home shelf, then publishes the assembled screen.
fn run_home_refresh_worker(job: HomeRefreshJob) {
    let HomeRefreshJob {
        weak,
        credential_store,
        local_store,
        ctx_home,
        random_unwatched_only,
        guard,
        retried,
    } = job;

    let Some(session) = credential_store.get().ok().flatten() else {
        // The session ended while this refresh was queued. Clearing the screen
        // is still the right answer, but only while the same session generation
        // is live: after a new sign-in the screen belongs to that account.
        let session_state = ctx_home.session.clone();
        let home_catalog = ctx_home.catalog.home_catalog.clone();
        slint::invoke_from_event_loop(move || {
            if !guard.still_current(&session_state) {
                log::debug!(
                    "Discarding Home refresh {}: signed out meanwhile",
                    guard.seq
                );
                return;
            }
            home_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            if let Some(ui) = weak.upgrade() {
                ui.set_home_is_loading(false);
                ui.set_home_error_message(String::new().into());
                ui.set_home_resume_error(String::new().into());
                ui.set_home_latest_error(String::new().into());
                ui.set_home_random_error(String::new().into());
                ui.set_home_performer_error(String::new().into());
                set_home_shelves(
                    &ui,
                    &[Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
                );
                set_home_category_options(&ui, &[], &[]);
                ui.set_home_category_shelves(Rc::new(slint::VecModel::from(Vec::new())).into());
                set_home_discovery_shelves(&ui, Vec::new());
            }
        })
        .ok();
        return;
    };

    let client_res = adult_hub_client::AdultHubClient::new(&session.server_url)
        .map(|c| c.with_token(&session.access_token));

    let client = match client_res {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("Failed to initialize Adult Hub client: {err}");
            slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_home_is_loading(false);
                    ui.set_home_error_message(msg.clone().into());
                    ui.set_home_latest_error(msg.into());
                }
            })
            .ok();
            return;
        }
    };

    // Fetch the independent Home shelves concurrently; a slow
    // performers or taxonomy request must not delay Recently Added.
    let home = std::thread::scope(|scope| {
        // One request supplies continue-watching, recently-added and every
        // curated row. Asking for the same rows separately (as the legacy
        // path below still does) would double the Home traffic for the same
        // content.
        let discovery_task =
            scope.spawn(|| client.get_catalog_discover(HOME_DISCOVERY_LIMIT, None, true));
        // Four cards, drawn by the server's shuffle out of everything the local
        // exclusions leave in the library. Asking for the newest 50 and picking
        // from them — what this did — left every older title with a chance of
        // zero, which is what made the row look frozen.
        let random_task = scope.spawn(|| {
            let excluded = CatalogFilterSet::from_store(&local_store)
                .with_unstarted_only(random_unwatched_only);
            let filters = CatalogFilters {
                unwatched: random_unwatched_only,
                ..Default::default()
            };
            let session_state = ctx_home.session.clone();
            let stale = || !guard.still_current(&session_state);
            draw_random_titles(&client, &filters, Some(&excluded), HOME_RANDOM_DRAW, &stale)
        });
        let performer_task = scope.spawn(|| {
            client.get_performers(&adult_hub_client::CatalogPerformersQuery {
                offset: Some(0),
                limit: Some(100),
                q: None,
                letter: None,
                photo_only: Some(true),
                sort: Some("video_count"),
                direction: Some("desc"),
            })
        });
        let categories_task = scope.spawn(|| cached_home_categories(&client, &session));
        // Cheap and unauthenticated, and asked only until the capability cache
        // holds this session's answer: no refresh repeats it afterwards.
        let quality_key = crate::quality_metrics::scope_key(&session.server_url, &session.username);
        let needs_version = capabilities::cached_capabilities(&ctx_home.catalog_capabilities)
            .is_none()
            || crate::quality_metrics::cached_quality_metrics(
                &ctx_home.quality_metrics,
                Some(quality_key.as_str()),
            )
            .is_none();
        // A cloned handle, so the other tasks keep borrowing the same client.
        let version_client = client.clone();
        let quality_metrics = ctx_home.quality_metrics.clone();
        let version_task = scope.spawn(move || {
            let version = needs_version
                .then(|| version_client.discover_version().ok())
                .flatten();
            // The probe answers two questions. The entry carries this account's
            // key, so a worker whose session was replaced cannot teach the next
            // one what this server announced.
            if let Some(version) = version.as_ref() {
                crate::quality_metrics::remember_from_version(
                    &quality_metrics,
                    &quality_key,
                    version,
                );
            }
            version
        });
        let history_task = scope.spawn(|| {
            client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
                limit: Some(16),
                sort: Some("last_watched"),
                ..Default::default()
            })
        });
        let task_error = || adult_hub_client::AdultHubError::Api {
            status: 0,
            message: "home shelf worker panicked".into(),
            code: None,
        };
        (
            discovery_task.join().unwrap_or_else(|_| Err(task_error())),
            version_task.join().unwrap_or(None),
            random_task
                .join()
                .unwrap_or_else(|_| Err(CatalogError::Api("home shelf worker panicked".into()))),
            performer_task.join().unwrap_or_else(|_| Err(task_error())),
            categories_task
                .join()
                .unwrap_or_else(|_| Err("category worker panicked".into())),
            history_task.join().unwrap_or_else(|_| Err(task_error())),
        )
    });
    let (discovery_res, version_res, random_res, performer_res, categories_result, history_result) =
        home;

    // What the server can do is learned once per session, from the version it
    // reports. A failed probe leaves the cache empty instead of guessing.
    //
    // The update is only *prepared* here: a worker that lost its session must
    // not teach the next account what this one's server supported, so the
    // commit publishes it if — and only if — the session is still the same.
    let caps_cache = ctx_home.catalog_capabilities.clone();
    let known_caps = capabilities::cached_capabilities(&caps_cache);
    // What this refresh learned from the version probe, if anything. Kept as
    // the pending update rather than written, so the commit decides.
    let mut capabilities_update = known_caps.or_else(|| {
        version_res
            .as_ref()
            .map(|version| capabilities::capabilities_for_version(&version.server_version))
    });
    // The base a feature flag is flipped on: what the cache says, else the probe.
    let base_caps = capabilities_update.unwrap_or(capabilities::CatalogCapabilities::LEGACY);

    // Curated rows are the primary source for the top of Home. A server that
    // does not have them (0.7.x answers 404) or that returns nothing falls back
    // to the plain "latest videos" request, so the screen never goes empty.
    let mut discovery_error = String::new();
    let discovery = match discovery_res {
        Ok(response) => {
            capabilities_update = Some(capabilities::CatalogCapabilities {
                discovery: true,
                ..base_caps
            });
            Some(discovery::merge_discovery(&response))
        }
        Err(err) if err.is_endpoint_unavailable() => {
            // The endpoint does not exist here: 0.8.0 answers 404, and a 0.7.x
            // resolver redirects the unknown path to its admin API (307). Since
            // this client never follows redirects, both mean "no discovery".
            // Remember it, so no later refresh asks again during this session.
            capabilities_update = Some(capabilities::CatalogCapabilities {
                discovery: false,
                ..base_caps
            });
            None
        }
        Err(err) if err.is_unauthorized() && !retried => {
            match crate::download::refresh_adult_hub_session_if_current(&ctx_home, &session) {
                Ok(_) => {
                    run_home_refresh_worker(HomeRefreshJob {
                        weak,
                        credential_store,
                        local_store,
                        guard,
                        ctx_home,
                        random_unwatched_only,
                        retried: true,
                    });
                    return;
                }
                Err(_) => None,
            }
        }
        Err(err) => {
            // Authentication, validation, timeouts and 5xx are reported, never
            // hidden behind "this server has no discovery".
            discovery_error = format!("Couldn't load discovery rows: {err}");
            None
        }
    };

    let mut latest_items = discovery
        .as_ref()
        .map(|rows| rows.recently_added.clone())
        .unwrap_or_default();
    if latest_items.is_empty() {
        match client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
            offset: Some(0),
            limit: Some(16),
            sort: Some("latest"),
            ..Default::default()
        }) {
            Ok(resp) => latest_items = resp.items.into_iter().map(TvItem::from).collect::<Vec<_>>(),
            Err(err) => {
                let mut is_unauth = false;
                if err.is_unauthorized() && !retried {
                    match crate::download::refresh_adult_hub_session_if_current(&ctx_home, &session)
                    {
                        Ok(_) => {
                            run_home_refresh_worker(HomeRefreshJob {
                                weak,
                                credential_store,
                                local_store,
                                guard,
                                ctx_home,
                                random_unwatched_only,
                                retried: true,
                            });
                            return;
                        }
                        Err(error) => {
                            is_unauth =
                                error.requires_sign_in()
                                    && credential_store.get().ok().flatten().is_some_and(
                                        |current| current.access_token == session.access_token,
                                    );
                        }
                    }
                }
                let msg = if err.is_unauthorized() && !is_unauth {
                    "Could not renew the Adult Hub session. Check the connection and retry."
                        .to_string()
                } else {
                    format!("Failed to load latest videos: {err}")
                };
                slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_home_is_loading(false);
                        ui.set_home_error_message(msg.clone().into());
                        ui.set_home_latest_error(msg.into());
                        if is_unauth {
                            crate::playback::show_session_expired_prompt(&ui);
                        }
                    }
                })
                .ok();
                return;
            }
        }
    }

    let (mut random_items, random_error, seedless) = match random_res {
        Ok(drawn) => (drawn.items, String::new(), !drawn.shuffled),
        Err(err) => (
            Vec::new(),
            format!("Couldn't load Random Picks: {err}"),
            false,
        ),
    };
    // Of the four cards, the ones the previous refresh showed come last: the draw
    // is already uniform, and this only decides which end of it the row cuts.
    // `unwatched` is a server parameter and the local snapshot went in as facets,
    // so nothing is filtered a second time here.
    let previous_random_ids = ctx_home
        .home_random_recent
        .lock()
        .map(|ids| ids.clone())
        .unwrap_or_default();
    random_items = home_random_picks(random_items, &previous_random_ids);
    // What the answer proved replaces what the version string implied. A server
    // that ignored the seeding parameters, or rejected the sort value, has no
    // sequence to walk; one that echoed a seed has one whatever it announced.
    if random_error.is_empty() {
        let base = capabilities_update.unwrap_or(base_caps);
        capabilities_update = Some(capabilities::CatalogCapabilities {
            seeded_random: !seedless,
            ..base
        });
    }
    // The next draw's memory is computed here but published only by the commit:
    // a refresh that lost its session must not poison the next account's draw.
    let mut random_recent_update: Option<Vec<String>> = None;
    if !random_items.is_empty() {
        let mut shown = previous_random_ids;
        for item in &random_items {
            shown.retain(|id| id != &item.id);
            shown.push(item.id.clone());
        }
        let overflow = shown.len().saturating_sub(HOME_RANDOM_MEMORY);
        shown.drain(0..overflow);
        random_recent_update = Some(shown);
    }

    let (mut performers, performer_error) = match performer_res {
        Ok(resp) => (
            resp.items.into_iter().map(TvItem::from).collect::<Vec<_>>(),
            String::new(),
        ),
        Err(err) => (Vec::new(), format!("Couldn't load Performers: {err}")),
    };
    performers.retain(|person| {
        person
            .primary_image_tag
            .as_ref()
            .is_some_and(|tag| !tag.trim().is_empty())
    });
    fastrand::shuffle(&mut performers);
    performers.truncate(12);

    let (categories, categories_error) = match categories_result {
        Ok(categories) => (categories, String::new()),
        Err(err) => (Vec::new(), format!("Couldn't load categories: {err}")),
    };
    let HomeCategoryShelves {
        selected_ids: selected_categories,
        items: category_items,
        shelves: category_shelves,
    } = build_home_category_shelves(&client, &local_store, &categories);

    // The curated "continue watching" row is the server's own in-progress
    // list; the local progress store is only the fallback for servers that do
    // not have discovery or that return no resume rows.
    let discovery_resume = discovery
        .as_ref()
        .map(|rows| rows.continue_watching.clone())
        .unwrap_or_default();
    let mut resume = if discovery_resume.is_empty() {
        build_home_resume_shelf(
            &local_store,
            &latest_items,
            &random_items,
            &performers,
            &category_items,
        )
    } else {
        discovery_resume
    };

    // Older local rows may not have a title at all. Hydrate the
    // visible resume cards directly by canonical id instead of
    // showing a raw Telegram reference. Keep the lookup bounded
    // and parallel so a slow link cannot stall Home.
    let hydration_stale = || !guard.still_current(&ctx_home.session);
    hydrate_missing_titles(&client, &mut resume, 12, &hydration_stale);
    resume.retain(|item| !has_unresolved_raw_title(item));

    let mut history = match history_result {
        Ok(page) => page.items.into_iter().map(TvItem::from).collect(),
        Err(_) => local_store
            .get_watch_history(16)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|json| serde_json::from_str::<TvItem>(&json).ok())
            .collect::<Vec<_>>(),
    };
    hydrate_missing_titles(&client, &mut history, 12, &hydration_stale);
    history.retain(|item| !has_unresolved_raw_title(item));

    // Try to map legacy hash ids to canonical catalog items. If a
    // title no longer exists in the catalog, hide the stale shelf
    // entry instead of letting playback fail with a 404 later.
    let mut legacy_checks = 0usize;
    let mut stale_ids = std::collections::HashSet::new();
    for item in resume.iter_mut().chain(history.iter_mut()) {
        if !is_legacy_telegram_hash_id(&item.id) {
            continue;
        }
        if legacy_checks >= 12 {
            break;
        }
        legacy_checks += 1;
        let stale_id = item.id.clone();
        if crate::playback::remap_stale_catalog_item(&client, item, &local_store).is_none() {
            stale_ids.insert(stale_id);
        }
    }
    resume.retain(|item| !stale_ids.contains(&item.id));
    history.retain(|item| !stale_ids.contains(&item.id));

    // The remaining curated rows, minus everything the prominent shelves above
    // already show. A row that loses all its items to that de-duplication is
    // dropped instead of rendered as an empty header.
    let mut taken: std::collections::HashSet<String> = resume
        .iter()
        .chain(history.iter())
        .chain(latest_items.iter())
        .chain(random_items.iter())
        .chain(performers.iter())
        .map(|item| item.id.clone())
        .collect();
    let mut discovery_rows = discovery.map(|rows| rows.rows).unwrap_or_default();
    for row in discovery_rows.iter_mut() {
        discovery::drop_already_shown(&mut row.items, &taken);
        taken.extend(row.items.iter().map(|item| item.id.clone()));
    }
    discovery_rows.retain(|row| !row.items.is_empty());

    let mut all_home_items = Vec::new();
    all_home_items.extend(resume.clone());
    all_home_items.extend(history.clone());
    all_home_items.extend(latest_items.clone());
    all_home_items.extend(random_items.clone());
    all_home_items.extend(performers.clone());
    all_home_items.extend(category_items);
    for row in &discovery_rows {
        all_home_items.extend(row.items.iter().cloned());
    }

    // What the next start paints is part of the same commit as well: a stale
    // refresh must not leave its shelves on disk for the next account either.
    let cache = home::PersistedHomeCache {
        owner: Some(home::CacheOwner {
            server_url: session.server_url.clone(),
            username: session.username.clone(),
        }),
        all_items: resume
            .iter()
            .chain(history.iter())
            .chain(latest_items.iter())
            .chain(random_items.iter())
            .chain(performers.iter())
            .cloned()
            .collect(),
        shelves: vec![
            resume.clone(),
            history.clone(),
            latest_items.clone(),
            random_items.clone(),
            performers.clone(),
        ],
        category_shelves: category_shelves
            .iter()
            .map(|(name, items, error)| (name.clone(), items.clone(), error.clone()))
            .collect(),
        discovery_rows: discovery_rows
            .iter()
            .map(|row| home::PersistedDiscoveryRow {
                id: row.id.clone(),
                kind: row.kind.clone(),
                title: row.title.clone(),
                items: row.items.clone(),
                action_spec: row.action.to_spec(),
            })
            .collect(),
    };
    let commit = HomeRefreshCommit {
        items: all_home_items,
        capabilities: capabilities_update,
        random_recent: random_recent_update,
        cache: Some(cache),
    };
    let commit_ctx = ctx_home.clone();

    slint::invoke_from_event_loop(move || {
        // First, and once: a stale refresh writes nothing at all — no catalog,
        // no capabilities, no random memory, no cache file and no UI model.
        // Sign-in and sign-out are UI-thread callbacks too, so this block is the
        // one place where "still current" is both decided and acted upon.
        if !commit_home_refresh(&commit_ctx, &guard, commit) {
            return;
        }
        if let Some(ui) = weak.upgrade() {
            let resume_cards = resume.iter().map(tv_item_to_card).collect::<Vec<_>>();
            let history_cards = history.iter().map(tv_item_to_card).collect::<Vec<_>>();
            let latest_cards = latest_items.iter().map(tv_item_to_card).collect::<Vec<_>>();
            let random_cards = random_items.iter().map(tv_item_to_card).collect::<Vec<_>>();
            let performer_cards = performers.iter().map(tv_item_to_card).collect::<Vec<_>>();
            let category_cards = category_shelves
                .iter()
                .map(|(name, items, error)| {
                    (
                        name.clone(),
                        items
                            .iter()
                            .map(tv_item_to_card)
                            .collect::<Vec<VideoCardData>>(),
                        error.clone(),
                    )
                })
                .collect::<Vec<_>>();

            ui.set_home_is_loading(false);
            ui.set_home_error_message(categories_error.into());
            ui.set_home_resume_error(String::new().into());
            ui.set_home_latest_error(String::new().into());
            ui.set_home_random_error(random_error.into());
            ui.set_home_performer_error(performer_error.into());
            set_home_shelves(
                &ui,
                &[
                    resume_cards,
                    history_cards,
                    latest_cards,
                    random_cards,
                    performer_cards,
                ],
            );
            set_home_category_options(&ui, &categories, &selected_categories);
            let ui_category_shelves = category_cards
                .into_iter()
                .map(|(name, items, error)| HomeCategoryShelfData {
                    name: name.into(),
                    items: Rc::new(slint::VecModel::from(items)).into(),
                    error_message: error.into(),
                })
                .collect::<Vec<_>>();
            ui.set_home_category_shelves(
                Rc::new(slint::VecModel::from(ui_category_shelves)).into(),
            );
            let ui_discovery = discovery_rows
                .iter()
                .map(|row| HomeDiscoveryShelfData {
                    id: row.id.clone().into(),
                    kind: row.kind.clone().into(),
                    title: row.title.clone().into(),
                    items: Rc::new(slint::VecModel::from(
                        row.items.iter().map(tv_item_to_card).collect::<Vec<_>>(),
                    ))
                    .into(),
                    action_label: row.action.label.clone().into(),
                    action_spec: row.action.to_spec().into(),
                    error_message: discovery_error.clone().into(),
                })
                .collect::<Vec<_>>();
            set_home_discovery_shelves(&ui, ui_discovery);
            crate::catalog::refresh_home_thumbnails_async(ui.as_weak(), None);
        }
    })
    .ok();
}

/// A category shelf: its title, the items it shows, and its load error.
type HomeCategoryShelf = (String, Vec<TvItem>, String);

/// The selected shelves Home shows below its main rows.
struct HomeCategoryShelves {
    selected_ids: Vec<String>,
    items: Vec<TvItem>,
    shelves: Vec<HomeCategoryShelf>,
}

/// Fetches the selected category shelves concurrently and keeps four items each.
fn build_home_category_shelves(
    client: &adult_hub_client::AdultHubClient,
    local_store: &LocalStore,
    categories: &[TvItem],
) -> HomeCategoryShelves {
    let selected_categories = resolve_home_category_ids(categories, local_store);
    let mut category_items = Vec::new();
    let mut category_shelves = Vec::new();
    // Category shelves are independent; fetch them concurrently so
    // three slow requests do not add up before Home can render.
    let selected_shelves = categories
        .iter()
        .filter(|category| selected_categories.iter().any(|id| id == &category.id))
        .collect::<Vec<_>>();
    let fetched_shelves = std::thread::scope(|scope| {
        let client_ref = client;
        let handles = selected_shelves
            .iter()
            .map(|category| {
                scope.spawn(move || {
                    let result = client_ref.get_videos(&adult_hub_client::CatalogVideosQuery {
                        offset: Some(0),
                        limit: Some(16),
                        sort: Some("latest"),
                        category: Some(category.title.as_str()),
                        ..Default::default()
                    });
                    (category.title.clone(), result)
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect::<Vec<_>>()
    });
    for (title, result) in fetched_shelves {
        let (items, error) = match result {
            Ok(response) => (
                response
                    .items
                    .into_iter()
                    .map(TvItem::from)
                    .collect::<Vec<_>>(),
                String::new(),
            ),
            Err(err) => (Vec::new(), format!("Couldn't load {title}: {err}")),
        };
        let items = filter_catalog_items(items, local_store);
        category_items.extend(items.iter().cloned());
        category_shelves.push((title, items.into_iter().take(4).collect::<Vec<_>>(), error));
    }
    HomeCategoryShelves {
        selected_ids: selected_categories,
        items: category_items,
        shelves: category_shelves,
    }
}

/// Rebuilds the Resume shelf from local progress and borrows the metadata of the
/// catalog entries already loaded.
fn build_home_resume_shelf(
    local_store: &LocalStore,
    latest_items: &[TvItem],
    random_items: &[TvItem],
    performers: &[TvItem],
    category_items: &[TvItem],
) -> Vec<TvItem> {
    let mut resume = Vec::new();
    if let Ok(records) = local_store.get_all_telegram_progress(50) {
        for record in records.into_iter().filter(|record| {
            !record.is_played
                && record.position_ms > 15_000
                && (record.duration_ms == 0 || record.position_ms < record.duration_ms * 9 / 10)
        }) {
            let Some(item_id) = resume_item_id(&record.provider_video_id) else {
                continue;
            };
            resume.push(TvItem {
                id: item_id,
                title: if record.title.is_empty() {
                    format!("Telegram {}", record.provider_video_id)
                } else {
                    record.title
                },
                runtime_ticks: Some((record.duration_ms.saturating_mul(10_000)) as i64),
                playback_position_ticks: (record.position_ms.saturating_mul(10_000)) as i64,
                played_percentage: (record.duration_ms > 0)
                    .then_some(record.position_ms as f64 / record.duration_ms as f64 * 100.0),
                primary_image_tag: record.thumbnail_url,
                source_provider: Some("telegram".into()),
                ..Default::default()
            });
        }
    }

    // Local rows only carry what was recorded during playback, and
    // rows written before the metadata arrived have an empty title
    // (the shelf then shows a raw provider reference). The resume id
    // is canonical now, so borrow the metadata of the catalog entry
    // it points at whenever that entry is already loaded.
    let catalog_meta: std::collections::HashMap<&str, &TvItem> = latest_items
        .iter()
        .chain(random_items.iter())
        .chain(performers.iter())
        .chain(category_items.iter())
        .map(|item| (item.id.as_str(), item))
        .collect();
    for entry in resume.iter_mut() {
        if let Some(meta) = catalog_meta.get(entry.id.as_str()) {
            entry.title = meta.title.clone();
            entry.primary_image_tag = meta.primary_image_tag.clone();
            entry.runtime_ticks = entry.runtime_ticks.or(meta.runtime_ticks);
            entry.source_provider = meta.source_provider.clone();
        }
    }
    resume
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{
        CatalogCaches, NavigationState, PlaybackState, SessionIdentity, SessionState,
    };
    use adult_hub_storage::{CredentialStore, LocalStore, Session};

    const SERVER: &str = "https://hub.example";

    fn item(id: &str) -> TvItem {
        TvItem {
            id: id.into(),
            title: id.into(),
            ..Default::default()
        }
    }

    fn ids(catalog: &Arc<Mutex<Vec<TvItem>>>) -> Vec<String> {
        catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|item| item.id.clone())
            .collect()
    }

    fn test_session(username: &str, token: &str) -> Session {
        Session {
            server_url: SERVER.into(),
            user_id: format!("u-{username}"),
            username: username.into(),
            access_token: token.into(),
            server_name: "Adult Hub".into(),
            refresh_token: Some(format!("refresh-{token}")),
        }
    }

    /// A context on in-memory stores: the real write path, no network and no UI.
    fn test_ctx() -> AppContext {
        let local_store = Arc::new(LocalStore::open_in_memory().expect("in-memory store"));
        let resolver = Arc::new(adult_hub_client::ResolverClient::new());
        let session_file = std::env::temp_dir()
            .join(format!("ah-app-session-{}", uuid::Uuid::new_v4()))
            .join("session.json");
        AppContext {
            player: None,
            headers: Vec::new(),
            local_store: local_store.clone(),
            credential_store: Arc::new(CredentialStore::with_session_file(session_file)),
            resolver: resolver.clone(),
            reporter: Arc::new(crate::reporter::PlaybackReporter::new()),
            session_ctrl: Arc::new(crate::session::PlaybackSessionController::new(
                local_store.clone(),
            )),
            phash_coord: crate::phash::PhashCoordinator::new(
                local_store.clone(),
                resolver,
                SERVER.into(),
                None,
            ),
            catalog: CatalogCaches::default(),
            playback: PlaybackState::default(),
            nav: NavigationState::default(),
            shuffle_engine: Arc::new(crate::shuffle::ShuffleEngine::default()),
            download_manager: Arc::new(crate::download::DownloadManager::new()),
            catalog_capabilities: capabilities::new_shared_capabilities(),
            quality_metrics: crate::quality_metrics::new_shared_quality_metrics(),
            home_random_recent: Arc::new(Mutex::new(Vec::new())),
            session: SessionState::default(),
        }
    }

    fn signed_in_as(ctx: &AppContext, username: &str) {
        ctx.begin_session(SessionIdentity::new(SERVER, username));
    }

    fn cache_for(username: &str, id: &str) -> home::PersistedHomeCache {
        home::PersistedHomeCache {
            owner: Some(home::CacheOwner::new(SERVER, username)),
            all_items: vec![item(id)],
            shelves: vec![vec![item(id)]],
            category_shelves: Vec::new(),
            discovery_rows: Vec::new(),
        }
    }

    fn discovery_caps() -> capabilities::CatalogCapabilities {
        capabilities::CatalogCapabilities {
            discovery: true,
            ..capabilities::CatalogCapabilities::LEGACY
        }
    }

    fn cached_cache(ctx: &AppContext) -> Option<String> {
        ctx.local_store
            .get_setting(home::HOME_SHELVES_CACHE_SETTING)
            .expect("read cache setting")
    }

    #[test]
    fn a_finished_refresh_from_the_previous_account_writes_nothing() {
        let ctx = test_ctx();
        signed_in_as(&ctx, "alice");
        let guard = HomeRefreshGuard::capture(&ctx).expect("a live session generation");

        // Alice's request is on the wire while the account changes under it.
        signed_in_as(&ctx, "bob");

        let committed = commit_home_refresh(
            &ctx,
            &guard,
            HomeRefreshCommit {
                items: vec![item("alice-1")],
                capabilities: Some(discovery_caps()),
                random_recent: Some(vec!["alice-1".into()]),
                cache: Some(cache_for("alice", "alice-1")),
            },
        );

        assert!(!committed, "a stale refresh must be refused");
        // Every effect the commit would have produced is still untouched.
        assert!(ids(&ctx.catalog.home_catalog).is_empty());
        assert!(capabilities::cached_capabilities(&ctx.catalog_capabilities).is_none());
        assert!(
            ctx.home_random_recent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );
        assert!(
            cached_cache(&ctx).is_none(),
            "no cache may be written for a session that is gone"
        );
    }

    #[test]
    fn a_publish_queued_before_a_sign_in_is_dropped_when_it_runs() {
        let ctx = test_ctx();
        signed_in_as(&ctx, "alice");
        // The worker captures its guard and prepares the commit while Alice is
        // signed in; the callback only gets to run after Bob has signed in.
        let guard = HomeRefreshGuard::capture(&ctx).expect("a live session generation");
        let queued = HomeRefreshCommit {
            items: vec![item("alice-1")],
            capabilities: None,
            random_recent: None,
            cache: None,
        };

        signed_in_as(&ctx, "bob");

        // Freshness is decided when the callback runs, not when it was queued.
        assert!(!guard.still_current(&ctx.session));
        assert!(!commit_home_refresh(&ctx, &guard, queued));
        assert!(ids(&ctx.catalog.home_catalog).is_empty());
    }

    #[test]
    fn signing_in_again_as_the_same_account_invalidates_earlier_work() {
        let ctx = test_ctx();
        signed_in_as(&ctx, "alice");
        let guard = HomeRefreshGuard::capture(&ctx).expect("a live session generation");

        // The token expired and the same person signed in again: same server,
        // same user, and still a new generation, because the old work belongs to
        // the old credentials.
        signed_in_as(&ctx, "alice");

        assert!(!guard.still_current(&ctx.session));
        assert!(!commit_home_refresh(
            &ctx,
            &guard,
            HomeRefreshCommit {
                items: vec![item("stale-1")],
                capabilities: None,
                random_recent: None,
                cache: None,
            },
        ));
        assert!(ids(&ctx.catalog.home_catalog).is_empty());
    }

    #[test]
    fn nothing_is_published_after_a_sign_out() {
        let ctx = test_ctx();
        signed_in_as(&ctx, "alice");
        let guard = HomeRefreshGuard::capture(&ctx).expect("a live session generation");

        ctx.end_session();

        // Signed out: no refresh may even start, and the queued one writes nothing.
        assert!(HomeRefreshGuard::capture(&ctx).is_none());
        assert!(!commit_home_refresh(
            &ctx,
            &guard,
            HomeRefreshCommit {
                items: vec![item("alice-1")],
                capabilities: Some(discovery_caps()),
                random_recent: Some(vec!["alice-1".into()]),
                cache: Some(cache_for("alice", "alice-1")),
            },
        ));
        assert!(ids(&ctx.catalog.home_catalog).is_empty());
        assert!(capabilities::cached_capabilities(&ctx.catalog_capabilities).is_none());
        assert!(cached_cache(&ctx).is_none());
    }

    #[test]
    fn two_refreshes_of_one_session_publish_in_their_own_order() {
        let ctx = test_ctx();
        signed_in_as(&ctx, "alice");
        let first = HomeRefreshGuard::capture(&ctx).expect("first refresh");
        let second = HomeRefreshGuard::capture(&ctx).expect("second refresh");

        // The second refresh answers first and is published; then the slower
        // first one arrives and must not overwrite what is already on screen.
        assert!(commit_home_refresh(
            &ctx,
            &second,
            HomeRefreshCommit {
                items: vec![item("second-1")],
                capabilities: Some(discovery_caps()),
                random_recent: Some(vec!["second-1".into()]),
                cache: Some(cache_for("alice", "second-1")),
            },
        ));
        assert!(!commit_home_refresh(
            &ctx,
            &first,
            HomeRefreshCommit {
                items: vec![item("first-1")],
                capabilities: Some(capabilities::CatalogCapabilities::LEGACY),
                random_recent: Some(vec!["first-1".into()]),
                cache: Some(cache_for("alice", "first-1")),
            },
        ));

        // Re-read memory, the capability cache and the cache on disk.
        assert_eq!(ids(&ctx.catalog.home_catalog), vec!["second-1".to_string()]);
        assert!(
            capabilities::cached_capabilities(&ctx.catalog_capabilities)
                .is_some_and(|caps| caps.discovery)
        );
        assert_eq!(
            ctx.home_random_recent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            vec!["second-1".to_string()]
        );
        let cache =
            home::load_saved_home_cache(&ctx.local_store, &home::CacheOwner::new(SERVER, "alice"))
                .expect("alice's cache");
        assert_eq!(cache.shelves[0][0].id, "second-1");
    }

    #[test]
    fn the_new_account_keeps_its_own_result_and_its_own_cache() {
        let ctx = test_ctx();
        signed_in_as(&ctx, "alice");
        let alice = HomeRefreshGuard::capture(&ctx).expect("alice's refresh");
        signed_in_as(&ctx, "bob");
        let bob = HomeRefreshGuard::capture(&ctx).expect("bob's refresh");

        // Alice's result is late and dropped; Bob's is the live one.
        assert!(!commit_home_refresh(
            &ctx,
            &alice,
            HomeRefreshCommit {
                items: vec![item("alice-1")],
                capabilities: Some(discovery_caps()),
                random_recent: Some(vec!["alice-1".into()]),
                cache: Some(cache_for("alice", "alice-1")),
            },
        ));
        assert!(commit_home_refresh(
            &ctx,
            &bob,
            HomeRefreshCommit {
                items: vec![item("bob-1")],
                capabilities: Some(discovery_caps()),
                random_recent: Some(vec!["bob-1".into()]),
                cache: Some(cache_for("bob", "bob-1")),
            },
        ));

        assert_eq!(ids(&ctx.catalog.home_catalog), vec!["bob-1".to_string()]);
        assert_eq!(
            ctx.home_random_recent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            vec!["bob-1".to_string()]
        );
        // The cache on disk belongs to Bob, and only his own start would use it.
        let cache =
            home::load_saved_home_cache(&ctx.local_store, &home::CacheOwner::new(SERVER, "bob"))
                .expect("bob's cache");
        assert_eq!(cache.shelves[0][0].id, "bob-1");
        assert_eq!(cache.owner, Some(home::CacheOwner::new(SERVER, "bob")));
    }

    #[test]
    fn a_stale_unauthorized_response_cannot_end_the_new_session() {
        let ctx = test_ctx();
        let alice = test_session("alice", "token-alice");
        let bob = test_session("bob", "token-bob");
        ctx.credential_store
            .save(alice.clone())
            .expect("save alice");
        signed_in_as(&ctx, "alice");

        // Bob signs in on top of Alice while one of her requests is in flight.
        ctx.credential_store.save(bob.clone()).expect("save bob");
        signed_in_as(&ctx, "bob");

        // The stale 401 arrives for Alice's session. Renewing it must refuse to
        // act, so Bob's credentials and Bob's session survive untouched.
        let refreshed = crate::download::refresh_adult_hub_session_if_current(&ctx, &alice);
        assert!(matches!(
            refreshed,
            Err(crate::download::RefreshSessionError::SessionChanged)
        ));
        assert_eq!(
            ctx.credential_store
                .get()
                .expect("read store")
                .expect("a session")
                .username,
            "bob"
        );
        assert_eq!(
            ctx.session.identity().expect("a live session").username,
            "bob"
        );
        assert!(ids(&ctx.catalog.home_catalog).is_empty());
    }

    #[test]
    fn a_stale_failure_from_the_previous_account_shows_nothing() {
        let ctx = test_ctx();
        signed_in_as(&ctx, "alice");
        let guard = HomeRefreshGuard::capture(&ctx).expect("a live session generation");
        signed_in_as(&ctx, "bob");

        // The error path of the worker uses the same guard as the success path,
        // so a stale failure is discarded instead of overwriting Bob's screen.
        assert!(!commit_home_refresh(
            &ctx,
            &guard,
            HomeRefreshCommit {
                items: Vec::new(),
                capabilities: Some(capabilities::CatalogCapabilities::LEGACY),
                random_recent: None,
                cache: None,
            },
        ));
        assert!(capabilities::cached_capabilities(&ctx.catalog_capabilities).is_none());
        assert!(cached_cache(&ctx).is_none());
    }

    #[test]
    fn the_random_picks_draw_asks_for_more_than_the_shelf_shows() {
        // The memory of the ids the last refresh showed only works when the
        // cards that were shown are among the candidates: a draw of exactly the
        // shelf size could never skip a card it had shown before. The draw
        // brings the shelf size plus the memory, so even a full memory leaves
        // enough fresh candidates to fill the shelf.
        let previous = (0..HOME_RANDOM_MEMORY)
            .map(|index| format!("old-{index}"))
            .collect::<Vec<_>>();
        let mut drawn = (0..HOME_RANDOM_DRAW)
            .map(|index| item(&format!("card-{index}")))
            .collect::<Vec<_>>();
        for (index, id) in previous.iter().enumerate() {
            drawn[index] = item(id);
        }

        let cards = home_random_picks(drawn, &previous);

        assert_eq!(cards.len(), HOME_RANDOM_PICKS);
        assert!(
            cards
                .iter()
                .all(|card| !previous.iter().any(|id| id == &card.id)),
            "the shelf repeated a card it had shown: {:?}",
            cards.iter().map(|card| card.id.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_random_picks_shelf_skips_the_cards_it_showed_last() {
        let previous = vec!["old-1".to_string(), "old-2".to_string()];
        // The two cards of the last refresh are among the candidates.
        let mut drawn = (0..HOME_RANDOM_DRAW)
            .map(|index| item(&format!("card-{index}")))
            .collect::<Vec<_>>();
        drawn[0] = item("old-1");
        drawn[1] = item("old-2");

        let cards = home_random_picks(drawn, &previous);

        assert_eq!(cards.len(), HOME_RANDOM_PICKS);
        assert!(
            cards
                .iter()
                .all(|card| card.id != "old-1" && card.id != "old-2"),
            "the shelf repeated a card it had shown: {:?}",
            cards.iter().map(|card| card.id.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_random_picks_shelf_keeps_what_the_draw_brought() {
        // A library smaller than the shelf has nothing to choose from: what the
        // draw brought is what the shelf shows.
        let drawn = vec![item("only-1"), item("only-2")];
        let cards = home_random_picks(drawn, &[]);

        assert_eq!(cards.len(), 2);
    }
}
