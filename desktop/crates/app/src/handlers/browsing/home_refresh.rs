//! Home refresh: the network rebuild of the Home shelves and its worker.
//! Shelf rendering and the shared catalog state stay in `super`.
use super::*;

use super::fetch::hydrate_missing_titles;

use super::items::{is_legacy_telegram_hash_id, resume_item_id};
use super::state::CatalogViewSnapshot;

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
    let home_catalog = deps.ctx.catalog.home_catalog.clone();

    deps.catalog_views.borrow_mut().clear();
    let _ = local_store.remove_setting("home_shelves_cache_v1");
    ui.set_home_is_loading(true);
    ui.set_home_error_message(String::new().into());
    ui.set_home_resume_error(String::new().into());
    ui.set_home_latest_error(String::new().into());
    ui.set_home_random_error(String::new().into());
    ui.set_home_performer_error(String::new().into());
    let random_unwatched_only = ui.get_home_random_unwatched_only();

    let job = HomeRefreshJob {
        weak: ui.as_weak(),
        credential_store,
        local_store,
        home_catalog,
        ctx_home: deps.ctx.clone(),
        random_unwatched_only,
        retried: false,
    };
    std::thread::spawn(move || run_home_refresh_worker(job));
}

/// One Home rebuild, owned by the thread that runs it.
struct HomeRefreshJob {
    weak: slint::Weak<MainWindow>,
    credential_store: Arc<adult_hub_storage::CredentialStore>,
    local_store: Arc<LocalStore>,
    home_catalog: Arc<Mutex<Vec<TvItem>>>,
    ctx_home: AppContext,
    random_unwatched_only: bool,
    retried: bool,
}

/// Fetches every Home shelf, then publishes the assembled screen.
fn run_home_refresh_worker(job: HomeRefreshJob) {
    let HomeRefreshJob {
        weak,
        credential_store,
        local_store,
        home_catalog,
        ctx_home,
        random_unwatched_only,
        retried,
    } = job;

    let Some(session) = credential_store.get().ok().flatten() else {
        home_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        slint::invoke_from_event_loop(move || {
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
        let latest_task = scope.spawn(|| {
            client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
                offset: Some(0),
                limit: Some(16),
                sort: Some("latest"),
                ..Default::default()
            })
        });
        let random_task = scope.spawn(|| {
            client.get_catalog_videos(&adult_hub_client::CatalogVideosQuery {
                offset: Some(0),
                limit: Some(50),
                sort: Some("latest"),
                ..Default::default()
            })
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
            latest_task.join().unwrap_or_else(|_| Err(task_error())),
            random_task.join().unwrap_or_else(|_| Err(task_error())),
            performer_task.join().unwrap_or_else(|_| Err(task_error())),
            categories_task
                .join()
                .unwrap_or_else(|_| Err("category worker panicked".into())),
            history_task.join().unwrap_or_else(|_| Err(task_error())),
        )
    });
    let (latest_res, random_res, performer_res, categories_result, history_result) = home;

    let latest_items =
        match latest_res {
            Ok(resp) => resp.items.into_iter().map(TvItem::from).collect::<Vec<_>>(),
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
                                home_catalog,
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
                    "Could not renew the Adult Hub session. Check the connection and retry.".into()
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
        };

    let (mut random_items, random_error) = match random_res {
        Ok(resp) => (
            resp.items.into_iter().map(TvItem::from).collect::<Vec<_>>(),
            String::new(),
        ),
        Err(err) => (Vec::new(), format!("Couldn't load Random Picks: {err}")),
    };
    if random_unwatched_only {
        random_items.retain(|item| !item.is_played && item.playback_position_ticks == 0);
    }
    fastrand::shuffle(&mut random_items);
    random_items.truncate(4);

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

    let mut resume = build_home_resume_shelf(
        &local_store,
        &latest_items,
        &random_items,
        &performers,
        &category_items,
    );

    // Older local rows may not have a title at all. Hydrate the
    // visible resume cards directly by canonical id instead of
    // showing a raw Telegram reference. Keep the lookup bounded
    // and parallel so a slow link cannot stall Home.
    hydrate_missing_titles(&client, &mut resume, 12);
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
    hydrate_missing_titles(&client, &mut history, 12);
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

    let mut all_home_items = Vec::new();
    all_home_items.extend(resume.clone());
    all_home_items.extend(history.clone());
    all_home_items.extend(latest_items.clone());
    all_home_items.extend(random_items.clone());
    all_home_items.extend(performers.clone());
    all_home_items.extend(category_items);

    *home_catalog
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = all_home_items;

    slint::invoke_from_event_loop(move || {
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
