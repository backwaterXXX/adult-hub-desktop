#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::cognitive_complexity)]

mod catalog;
mod context;
mod demo;
mod diagnostics;
mod download;
mod handlers;
mod handoff;
mod logging;
mod options;
mod phash;
mod playback;
mod quality_metrics;
mod renderer;
mod reporter;
mod session;
pub mod shuffle;
mod startup;
mod system_info;
mod thumbnails;
mod updater;
mod window;

use adult_hub_client::{ResolverClient, ServiceUrlPolicy, ServiceUrlValidation};
use adult_hub_player::Player;
use adult_hub_storage::{CredentialStore, LocalStore, Session, default_db_path};
use catalog::sample_catalog_tv_items;
use context::{AppContext, CatalogCaches, NavigationState, PlaybackState};
use demo::{run_demo_shuffle, set_window_icon};
use options::{Options, initial_media};
use playback::{load_media, show_error, start_item_playback};
use renderer::install_renderer;
use reporter::PlaybackReporter;
use session::PlaybackSessionController;
use startup::{
    apply_session_thumbnail_urls, compact_local_store, create_main_window, install_shell_handlers,
    restore_saved_session, sync_initial_settings, try_relaunch_in_software_mode,
};
use std::cell::RefCell;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use window::{
    install_card_zoom_persistence, install_session_keepalive, install_window_close_handler,
    install_window_event_filter,
};

slint::include_modules!();

// The rest of the crate logs through `crate::log_debug` / `crate::log_startup`.
pub(crate) use logging::{
    DEBUG_MODE, debug_logging_enabled, fatal_startup_error, install_panic_logger, log_debug,
    log_startup, startup_log_path,
};

pub use handlers::controls::ASPECTS;

const LICENSES_TEXT: &str = include_str!("../../../../NOTICES.txt");

thread_local! {
    static APP_CLIPBOARD: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) };
}

pub(crate) fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    APP_CLIPBOARD.with(|clipboard| {
        let mut clipboard = clipboard.borrow_mut();
        if clipboard.is_none() {
            *clipboard = Some(arboard::Clipboard::new().map_err(|error| error.to_string())?);
        }
        clipboard
            .as_mut()
            .expect("clipboard initialized above")
            .set_text(text)
            .map_err(|error| error.to_string())
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "windows")]
    unsafe {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(dwProcessId: u32) -> i32;
        }
        const ATTACH_PARENT_PROCESS: u32 = 0xFFFFFFFF;
        AttachConsole(ATTACH_PARENT_PROCESS);
    }

    crate::diagnostics::init_logger();
    install_panic_logger();

    let options = Options::parse(std::env::args().skip(1))?;
    DEBUG_MODE.store(options.debug, std::sync::atomic::Ordering::Relaxed);

    let db_path = default_db_path();
    let mut store_fallback_reason: Option<String> = None;
    let local_store = match LocalStore::open(&db_path) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            log::warn!(
                "opening local store at {db_path:?} failed ({err}), falling back to in-memory store"
            );
            store_fallback_reason = Some(err.to_string());
            match LocalStore::open_in_memory() {
                Ok(store) => Arc::new(store),
                Err(mem_err) => {
                    // Without any store the app cannot start; fail through the
                    // startup-error path instead of panicking in the fallback.
                    let message = format!(
                        "cannot open the local store at {db_path:?} ({err}) and the in-memory fallback failed ({mem_err})"
                    );
                    fatal_startup_error(&message);
                    return Err(message.into());
                }
            }
        }
    };

    log_startup(&format!(
        "session start (debug={}, renderer-cli={})",
        options.debug,
        options.renderer.as_deref().unwrap_or("unset")
    ));
    log_debug(&format!(
        "startup: logs at {}, mpv will log through the app ring buffer",
        startup_log_path().display()
    ));
    let (ui, software_mode) = create_main_window(&local_store, &options)?;
    log_startup(&format!(
        "window created with the {} UI renderer",
        if software_mode { "software" } else { "OpenGL" }
    ));
    ui.set_software_ui_renderer(software_mode);
    if software_mode {
        ui.set_status("Software fallback: video opens in its own window".into());
    }
    if let Some(reason) = &store_fallback_reason {
        ui.set_status(
            format!(
                "Settings and history won't be saved this session (database unavailable: {reason})"
            )
            .into(),
        );
    }
    // An explicit size from the environment is used by the automated layout
    // checks. Restoring the saved geometry there would fight it, and storing it
    // back would replace the user's real window size with the test size.
    let forced_size: Option<(f32, f32)> = std::env::var("AH_WINDOW_SIZE")
        .ok()
        .and_then(|value| {
            let (width, height) = value.split_once('x')?;
            Some((width.parse().ok()?, height.parse().ok()?))
        })
        .filter(|(width, height)| *width >= 320.0 && *height >= 240.0);
    // The saved window rect is applied once the winit window exists (see
    // `apply_saved_window_geometry`): the validation and the DPI conversion
    // both need the live monitor list and scale factor, which do not exist
    // before the first show.
    if let Some((width, height)) = forced_size {
        ui.set_window_target_width(width);
        ui.set_window_target_height(height);
    }
    let geometry_store = forced_size.is_none().then(|| local_store.clone());
    let geometry_applied_successfully = Arc::new(AtomicBool::new(forced_size.is_some()));
    let _window_event_filter =
        install_window_event_filter(&ui, geometry_store, geometry_applied_successfully.clone());
    set_window_icon(&ui);
    ui.set_licenses_text(LICENSES_TEXT.into());
    let pkg_ver = env!("CARGO_PKG_VERSION");
    let commit = env!("ADULT_HUB_COMMIT_HASH");
    let dirty = if env!("ADULT_HUB_DIRTY") == "1" {
        "-dirty"
    } else {
        ""
    };
    let build_id = env!("ADULT_HUB_BUILD_ID");
    let build_date = env!("ADULT_HUB_BUILD_DATE");
    let ver_details =
        format!("v{pkg_ver} ({commit}{dirty}) · build: {build_id} · Built {build_date}");
    ui.set_app_version(pkg_ver.into());
    ui.set_app_version_details(ver_details.into());
    ui.set_build_id(build_id.into());

    // In software UI mode there is no shared OpenGL context, so mpv renders
    // video in its own window with an independent GPU/software pipeline.
    let player = match if software_mode {
        Player::new_native_video()
    } else {
        Player::new()
    } {
        Ok(player) => Some(Arc::new(player)),
        Err(error) => {
            log::error!("Player::new failed: {error}");
            show_error(&ui, error.to_string());
            None
        }
    };
    system_info::update_ui(&ui, player.as_deref());

    if let Some(player) = &player {
        if let Err(error) = player.set_volume(100.0) {
            log::warn!("cannot set initial volume: {error}");
        }
    }

    let initial_buffer_profile = local_store
        .get_setting("buffer_profile")
        .ok()
        .flatten()
        .and_then(|id| adult_hub_player::BufferProfile::from_id(&id))
        .unwrap_or(adult_hub_player::BufferProfile::Standard);
    if let Some(player) = &player {
        if let Err(error) = player.set_buffer_profile(initial_buffer_profile) {
            log::warn!("cannot set initial buffer profile: {error}");
        }
    }
    ui.set_buffer_profile(initial_buffer_profile.id().into());
    ui.set_buffer_profile_label(format!("Buffer: {}", initial_buffer_profile.name()).into());
    ui.set_buffer_profile_description(initial_buffer_profile.description().into());

    let _card_zoom_persistence = install_card_zoom_persistence(&ui, local_store.clone());
    let credential_store = Arc::new(CredentialStore::new());
    if let Ok(None) = credential_store.get()
        && let Ok(Some(legacy_session)) = local_store.load_legacy_session()
    {
        // Move a session saved by an older release (plaintext in SQLite) into the
        // platform credential store: Windows Credential Manager, or the owner-only
        // session file on other systems. The plaintext copy is removed either way.
        let _ = credential_store.save(legacy_session);
        let _ = local_store.clear_session();
    }
    let resolver = Arc::new(ResolverClient::new());
    let reporter = Arc::new(PlaybackReporter::new());
    let session_ctrl = Arc::new(PlaybackSessionController::new(local_store.clone()));

    let session_opt = credential_store.get().ok().flatten();
    let saved_resolver_url = local_store
        .get_setting("resolver_base_url")
        .ok()
        .flatten()
        .or_else(|| local_store.get_setting("resolver_url").ok().flatten())
        .or_else(|| session_opt.as_ref().map(|s| s.server_url.clone()))
        .unwrap_or_default();
    let approved_http_origins = local_store.approved_cleartext_origins().unwrap_or_default();
    let session_origin_approved = session_opt.as_ref().is_none_or(|session| {
        match ServiceUrlPolicy::inspect(&session.server_url, false) {
            ServiceUrlValidation::Valid(url) => {
                !url.uses_cleartext || approved_http_origins.contains(&url.origin)
            }
            ServiceUrlValidation::Invalid(_) => false,
        }
    });
    let initial_resolver_url = match ServiceUrlPolicy::inspect(&saved_resolver_url, false) {
        ServiceUrlValidation::Valid(url)
            if !url.uses_cleartext || approved_http_origins.contains(&url.origin) =>
        {
            if !saved_resolver_url.is_empty() && saved_resolver_url != url.normalized {
                let _ = local_store.set_setting("resolver_base_url", &url.normalized);
                let _ = local_store.set_setting("resolver_url", &url.normalized);
            }
            url.normalized
        }
        _ => {
            if !saved_resolver_url.is_empty() {
                // Older settings may contain a LAN HTTP resolver URL saved
                // before explicit consent existed. Remove it before any
                // resolver worker starts.
                let _ = local_store.set_setting("resolver_base_url", "");
                let _ = local_store.set_setting("resolver_url", "");
            }
            String::new()
        }
    };
    let initial_auth_token = session_opt
        .as_ref()
        .filter(|_| session_origin_approved)
        .map(|s| s.access_token.clone());
    if let Some(session) = session_opt.as_ref().filter(|_| session_origin_approved) {
        apply_session_thumbnail_urls(session, &initial_resolver_url);
    } else {
        thumbnails::set_resolver_base_url(&initial_resolver_url);
        thumbnails::set_resolver_auth_token(initial_auth_token.as_deref());
    }

    let phash_coord = phash::PhashCoordinator::new(
        local_store.clone(),
        resolver.clone(),
        initial_resolver_url.clone(),
        initial_auth_token,
    );

    let current_playing_item = Arc::new(Mutex::new(None));
    let cached_catalog = Arc::new(Mutex::new(Vec::new()));
    let autoplay_active = Arc::new(AtomicBool::new(false));
    let hwdec_active = Arc::new(AtomicBool::new(true));

    let home_catalog = Arc::new(Mutex::new(Vec::new()));

    let ctx = AppContext {
        player: player.clone(),
        headers: options.headers.clone(),
        local_store: local_store.clone(),
        credential_store: credential_store.clone(),
        resolver: resolver.clone(),
        reporter: reporter.clone(),
        session_ctrl: session_ctrl.clone(),
        phash_coord: phash_coord.clone(),
        catalog: CatalogCaches {
            cached_catalog: cached_catalog.clone(),
            home_catalog: home_catalog.clone(),
            ..Default::default()
        },
        playback: PlaybackState {
            current_playing_item: current_playing_item.clone(),
            autoplay_active: autoplay_active.clone(),
            hwdec_active: hwdec_active.clone(),
            ..Default::default()
        },
        nav: NavigationState::default(),
        shuffle_engine: Arc::new(crate::shuffle::ShuffleEngine::default()),
        download_manager: Arc::new(download::DownloadManager::new()),
        catalog_capabilities: crate::handlers::browsing::capabilities::new_shared_capabilities(),
        quality_metrics: crate::quality_metrics::new_shared_quality_metrics(),
        home_random_recent: Arc::new(Mutex::new(Vec::new())),
        session: crate::context::SessionState::default(),
    };

    let _session_keepalive = install_session_keepalive(&ui, &ctx);
    let _handoff = handoff::install(&ui, &ctx);

    // Deleting watch/search history leaves free pages behind; reclaim them off
    // the UI thread, and only when there is something worth rewriting.
    {
        let local_store = local_store.clone();
        std::thread::spawn(move || compact_local_store(&local_store));
    }

    sync_initial_settings(&ui, &local_store, &autoplay_active, &initial_resolver_url);

    let frame_pending = Arc::new(AtomicBool::new(false));
    let _polling_timer = handlers::install_all_handlers(&ui, &ctx, frame_pending.clone());

    {
        let weak = ui.as_weak();
        let credential_store = credential_store.clone();
        ui.on_retry_thumbnail(move |item| {
            let Some(handle) = weak.upgrade() else { return };
            let active_screen = handle.get_active_screen();
            let request = catalog::ThumbnailRequest::from(&item);
            let token = credential_store
                .get()
                .ok()
                .flatten()
                .map(|session| session.access_token);
            if active_screen == "home" {
                catalog::retry_home_thumbnail_async(weak.clone(), request, token);
                return;
            }
            let channel = active_screen == "channels";
            catalog::retry_thumbnail_async(weak.clone(), request, token, channel);
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_reflow_grid(move |catalog_columns, channel_columns| {
            let Some(ui) = weak.upgrade() else { return };
            catalog::reflow_grid(
                &ui,
                catalog_columns.max(1) as usize,
                channel_columns.max(1) as usize,
            );
        });
    }

    install_window_close_handler(
        &ui,
        &player,
        &reporter,
        &session_ctrl,
        &current_playing_item,
        &local_store,
        &geometry_applied_successfully,
        &ctx,
    );

    let pending_http_restore = Arc::new(Mutex::new(None::<Session>));
    restore_saved_session(
        &ui,
        &ctx,
        session_origin_approved,
        &initial_resolver_url,
        &pending_http_restore,
    );

    install_shell_handlers(
        &ui,
        &ctx,
        &pending_http_restore,
        &initial_resolver_url,
        &phash_coord,
    );

    if let Some(ref p) = player {
        let on_renderer_ready: Box<dyn FnOnce()> = if let Some(initial) = initial_media(&options) {
            let player = p.clone();
            let headers = options.headers.clone();
            let open_player = options.url.is_some();
            let ui_weak = ui.as_weak();
            let credential_store = credential_store.clone();
            let local_store = local_store.clone();
            let reporter = reporter.clone();
            let session_ctrl = session_ctrl.clone();
            let current_playing_item = current_playing_item.clone();
            let phash_coord = phash_coord.clone();
            Box::new(move || {
                let Some(ui) = ui_weak.upgrade() else { return };
                log::info!("on_renderer_ready invoked: initial={initial}");
                if initial == "sample" {
                    let sample_item = sample_catalog_tv_items()[0].clone();
                    start_item_playback(
                        &ui,
                        &player,
                        sample_item,
                        &headers,
                        &credential_store,
                        &local_store,
                        &reporter,
                        &session_ctrl,
                        &current_playing_item,
                        &phash_coord,
                    );
                } else {
                    load_media(&ui, &player, &initial, &headers);
                    ui.set_url_text(initial.into());
                }
                if open_player {
                    ui.set_active_screen("player".into());
                }
            })
        } else {
            Box::new(|| {})
        };
        if software_mode {
            // mpv's native window needs no shared GL renderer to wait for.
            on_renderer_ready();
        } else {
            install_renderer(&ui, p.clone(), &frame_pending, on_renderer_ready)?;
        }
    } else {
        ui.set_status("Ready.".into());
    }

    if options.demo_shuffle {
        run_demo_shuffle(&ui);
    }

    if let Err(error) = ui.show() {
        log_startup(&format!("showing the main window failed: {error}"));
        if !software_mode {
            // Exits this process when the software-mode child spawned.
            try_relaunch_in_software_mode(&format!("showing the main window failed: {error}"));
        }
        fatal_startup_error(&format!("could not show the main window: {error}"));
        return Err(error.into());
    }
    let loop_start = std::time::Instant::now();
    if let Err(error) = ui.run() {
        log_startup(&format!("the event loop terminated with an error: {error}"));
        if !software_mode && loop_start.elapsed() < Duration::from_secs(5) {
            // An immediate failure behaves like a failed start; a long session
            // that dies later is not answered with a renderer relaunch.
            try_relaunch_in_software_mode(&format!("the event loop failed on startup: {error}"));
        }
        return Err(error.into());
    }
    // The event loop owns the window from here on; the first Moved/Resized
    // event applies the saved geometry (or the geometry timer fallback does
    // within 600 ms), once monitors and the DPI scale factor are queryable.
    crate::log_debug(&format!(
        "session end: event loop exited normally after {} s",
        loop_start.elapsed().as_secs()
    ));
    let _ = local_store.set_setting("card_zoom", &format!("{:.4}", ui.get_card_zoom()));
    Ok(())
}

#[cfg(test)]
mod tests;
