//! Native window plumbing that rides on Slint's single winit event filter.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use adult_hub_client::TvItem;
use adult_hub_storage::LocalStore;
use slint::ComponentHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};

use crate::MainWindow;
use crate::context::AppContext;
use crate::log_startup;
use crate::playback;
use crate::reporter::PlaybackReporter;
use crate::session::PlaybackSessionController;

use super::geometry::{apply_saved_window_geometry, persist_window_geometry};

/// Handle card zoom and window geometry before Slint dispatches input. All
/// unrelated pointer and keyboard events stay on Slint's normal path.
/// Slint allows only one winit window-event handler per window, so the
/// geometry saver rides along with the zoom filter.
pub(crate) fn install_window_event_filter(
    ui: &MainWindow,
    geometry_store: Option<Arc<LocalStore>>,
    geometry_applied_successfully: Arc<AtomicBool>,
) -> (Rc<slint::Timer>, Rc<slint::Timer>) {
    use slint::ComponentHandle;

    let restore_timer = Rc::new(slint::Timer::default());
    let persist_timer = Rc::new(slint::Timer::default());

    let restore_completed = Rc::new(Cell::new(geometry_store.is_none()));
    let restore_retries = Rc::new(Cell::new(0u32));
    const MAX_RESTORE_RETRIES: u32 = 25; // 25 * 100ms = 2.5s maximum before fallback

    if geometry_store.is_some() {
        log_startup("window geometry: restore initiated");
        let weak = ui.as_weak();
        let store = geometry_store.clone();
        let completed = restore_completed.clone();
        let retries = restore_retries.clone();
        let applied_flag = geometry_applied_successfully.clone();
        let timer_stop = restore_timer.clone();

        restore_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                if completed.get() {
                    timer_stop.stop();
                    return;
                }
                let (Some(store), Some(ui)) = (store.as_ref(), weak.upgrade()) else {
                    return;
                };
                let attempt = retries.get() + 1;
                retries.set(attempt);
                let allow_fallback = attempt >= MAX_RESTORE_RETRIES;
                if attempt == 1 || attempt % 5 == 0 {
                    log_startup(&format!(
                        "window geometry: retrying restore (attempt {attempt}/{MAX_RESTORE_RETRIES})"
                    ));
                }
                let ok = apply_saved_window_geometry(&ui, store, allow_fallback);
                if ok {
                    completed.set(true);
                    timer_stop.stop();
                    applied_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    ui.set_app_ready(true);
                    log_startup("window geometry: restore completed successfully (timer)");
                }
            },
        );
    } else {
        geometry_applied_successfully.store(true, std::sync::atomic::Ordering::SeqCst);
        ui.set_app_ready(true);
    }

    {
        let weak = ui.as_weak();
        let store = geometry_store.clone();
        persist_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(500),
            move || {
                let (Some(store), Some(ui)) = (store.as_ref(), weak.upgrade()) else {
                    return;
                };
                if !ui.get_is_fullscreen() {
                    persist_window_geometry(&ui, store, "deferred");
                }
            },
        );
        persist_timer.stop();
    }

    let event_restore_store = geometry_store.clone();
    let event_restore_completed = restore_completed.clone();
    let event_restore_applied = geometry_applied_successfully.clone();
    let event_restore_timer = restore_timer.clone();
    let event_persist_timer = persist_timer.clone();
    let event_weak = ui.as_weak();

    let weak = ui.as_weak();
    // Keep Winit's modifier events and physical Ctrl key transitions, with
    // Windows key-state checks as a fallback for wheel messages that arrive
    // between keyboard and modifier events.
    let mut ctrl_modifier = false;
    let mut left_ctrl_down = false;
    let mut right_ctrl_down = false;
    ui.window()
        .on_winit_window_event(move |slint_window, event| {
            match event {
                winit::event::WindowEvent::Moved(_)
                | winit::event::WindowEvent::Resized(_)
                | winit::event::WindowEvent::ScaleFactorChanged { .. } => {
                    if !event_restore_completed.get() {
                        if let (Some(store), Some(ui)) = (
                            event_restore_store.as_ref(),
                            event_weak.upgrade(),
                        ) {
                            let ok = apply_saved_window_geometry(&ui, store, false);
                            if ok {
                                event_restore_completed.set(true);
                                event_restore_timer.stop();
                                event_restore_applied
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                                ui.set_app_ready(true);
                                log_startup(
                                    "window geometry: restore completed successfully (event-driven)",
                                );
                            }
                        }
                    } else if let (Some(_store), Some(ui)) = (
                        event_restore_store.as_ref(),
                        event_weak.upgrade(),
                    ) {
                        if !ui.get_is_fullscreen() {
                            event_persist_timer.restart();
                        }
                    }
                }
                winit::event::WindowEvent::ModifiersChanged(modifiers) => {
                    ctrl_modifier = modifiers.state().control_key();
                }
                winit::event::WindowEvent::KeyboardInput { event: key, .. } => {
                    use winit::keyboard::{KeyCode, PhysicalKey};
                    let is_down = key.state == winit::event::ElementState::Pressed;
                    match key.physical_key {
                        PhysicalKey::Code(KeyCode::ControlLeft) => left_ctrl_down = is_down,
                        PhysicalKey::Code(KeyCode::ControlRight) => right_ctrl_down = is_down,
                        _ => {}
                    }
                }
                winit::event::WindowEvent::Focused(false) => {
                    ctrl_modifier = false;
                    left_ctrl_down = false;
                    right_ctrl_down = false;
                }
                _ => {}
            }

            #[cfg(target_os = "windows")]
            let ctrl_held = {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                    GetAsyncKeyState, GetKeyState, VK_CONTROL,
                };
                ctrl_modifier
                    || left_ctrl_down
                    || right_ctrl_down
                    || (unsafe { GetKeyState(VK_CONTROL as i32) }) as u16 & 0x8000 != 0
                    || (unsafe { GetAsyncKeyState(VK_CONTROL as i32) }) as u16 & 0x8000 != 0
            };

            #[cfg(not(target_os = "windows"))]
            let ctrl_held = ctrl_modifier || left_ctrl_down || right_ctrl_down;

            let Some(ui) = weak.upgrade() else {
                return EventResult::Propagate;
            };
            let screen = ui.get_active_screen();
            let browse_surface = matches!(
                screen.as_str(),
                "browse" | "channels" | "performer-details" | "studio-details"
            );
            let modal_open = ui.get_is_fullscreen()
                || ui.get_catalog_filter_picker_visible()
                || ui.get_browse_subnav_menu_open()
                || ui.get_channel_picker_open()
                || ui.get_cleartext_consent_visible()
                || ui.get_licenses_visible()
                || ui.get_download_panel_open()
                || ui.get_resolver_prompt_dialog_visible()
                || ui.get_login_modal_visible()
                || ui.get_confirm_dialog_visible();
            if !browse_surface || modal_open {
                if ctrl_held {
                    crate::log_debug(&format!(
                        "zoom: Ctrl+wheel ignored (screen={screen}, modal={modal_open})"
                    ));
                }
                return EventResult::Propagate;
            }

            let text_input_focused = ui.get_text_input_focused();
            if let winit::event::WindowEvent::KeyboardInput { event: key, .. } = event {
                if ctrl_held
                    && key.state == winit::event::ElementState::Pressed
                    && !key.repeat
                    && !text_input_focused
                {
                    use winit::keyboard::{Key, KeyCode, PhysicalKey};
                    let key_action = match key.physical_key {
                        PhysicalKey::Code(KeyCode::Equal | KeyCode::NumpadAdd) => Some(1.0_f32),
                        PhysicalKey::Code(KeyCode::Minus | KeyCode::NumpadSubtract) => {
                            Some(-1.0_f32)
                        }
                        PhysicalKey::Code(KeyCode::Digit0 | KeyCode::Numpad0) => Some(0.0_f32),
                        _ => match key.logical_key.as_ref() {
                            Key::Character("+" | "=") => Some(1.0),
                            Key::Character("-") => Some(-1.0),
                            Key::Character("0") => Some(0.0),
                            _ => None,
                        },
                    };
                    if let Some(action) = key_action {
                        let zoom = if action == 0.0 {
                            1.0
                        } else {
                            (ui.get_card_zoom() + action * 0.1).clamp(0.6, 1.6)
                        };
                        ui.set_card_zoom(zoom);
                        return EventResult::PreventDefault;
                    }
                }
                return EventResult::Propagate;
            }

            let winit::event::WindowEvent::MouseWheel { delta, .. } = event else {
                return EventResult::Propagate;
            };
            // Ctrl+wheel is a zoom gesture, not text scrolling: keep it working
            // while the search field has focus (that focus used to swallow it).
            if !ctrl_held {
                return EventResult::Propagate;
            }

            let delta_y = match delta {
                winit::event::MouseScrollDelta::LineDelta(_, y) => f64::from(*y),
                winit::event::MouseScrollDelta::PixelDelta(position) => {
                    let scale = slint_window
                        .with_winit_window(|window| window.scale_factor())
                        .unwrap_or(1.0);
                    position.y / scale / 60.0
                }
            };
            if delta_y == 0.0 {
                return EventResult::Propagate;
            }

            // Winit reports wheel lines or high-resolution pixel deltas. Scale
            // linearly so touchpad movement remains smooth and small deltas count.
            let zoom = (f64::from(ui.get_card_zoom()) + delta_y * 0.1).clamp(0.6, 1.6);
            crate::log_debug(&format!("zoom: Ctrl+wheel -> {zoom:.2}"));
            ui.set_card_zoom(zoom as f32);
            EventResult::PreventDefault
        });

    (restore_timer, persist_timer)
}

/// Persists geometry and progress when the native title-bar close button is
/// used; the event loop is quit only after the flush.
#[allow(clippy::too_many_arguments)]
pub(crate) fn install_window_close_handler(
    ui: &MainWindow,
    player: &Option<Arc<adult_hub_player::Player>>,
    reporter: &Arc<PlaybackReporter>,
    session_ctrl: &Arc<PlaybackSessionController>,
    current_playing_item: &Arc<Mutex<Option<TvItem>>>,
    local_store: &Arc<LocalStore>,
    geometry_applied_successfully: &Arc<AtomicBool>,
    app_context: &crate::context::AppContext,
) {
    // Persist playback position and flush pending progress when the user
    // closes the desktop window with the native title-bar control.
    {
        let weak = ui.as_weak();
        let player = player.clone();
        let reporter = reporter.clone();
        let session_ctrl = session_ctrl.clone();
        let current_item = current_playing_item.clone();
        let local_store = local_store.clone();
        let geometry_applied = geometry_applied_successfully.clone();
        let app_context = app_context.clone();
        ui.window().on_close_requested(move || {
        crate::log_debug("window: native close requested");
        if let Some(ui) = weak.upgrade() {
            if geometry_applied.load(std::sync::atomic::Ordering::SeqCst) {
                persist_window_geometry(&ui, &local_store, "close");
            } else {
                log_startup("window: close requested before geometry restore completed; skipping persist to protect saved rect");
            }
            if ui.get_active_screen() == "player" {
                crate::log_debug("player: stopping playback before window close");
                playback::stop_active_playback_for_navigation(
                    &ui,
                    player.as_deref(),
                    &reporter,
                    &session_ctrl,
                    &current_item,
                    Some(&app_context.playback_quality_sink()),
                    Some(&app_context.playback.seek),
                );
            }
            if let Some(player) = &player {
                let _ = player.stop();
            }
            // The final progress checkpoint is queued on the checkpoint
            // worker; drain it before the event loop (and the process) exits.
            session_ctrl.flush_pending_checkpoints();
            // The quality report of the movie that was playing was queued a moment
            // ago on the reporter worker. A process that ends without the bounded
            // wait sign-out uses loses the last session of every closed app.
            if !reporter.flush_blocking(crate::reporter::FINAL_PROGRESS_TIMEOUT) {
                log::warn!("Final playback report was not confirmed before closing");
            }
            let _ = slint::quit_event_loop();
        }
        slint::CloseRequestResponse::HideWindow
    });
    }
}

pub(crate) fn install_card_zoom_persistence(
    ui: &MainWindow,
    local_store: Arc<LocalStore>,
) -> Rc<slint::Timer> {
    const KEY: &str = "card_zoom";

    let initial_zoom = local_store
        .get_setting(KEY)
        .ok()
        .flatten()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(0.6, 1.6))
        .unwrap_or(1.0);
    ui.set_card_zoom(initial_zoom);

    let pending_zoom = Rc::new(Cell::new(initial_zoom));
    let timer = Rc::new(slint::Timer::default());
    let save_value = pending_zoom.clone();
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(350),
        move || {
            let _ = local_store.set_setting(KEY, &format!("{:.4}", save_value.get()));
        },
    );

    let restart_timer = timer.clone();
    ui.on_card_zoom_changed(move |value| {
        pending_zoom.set(value.clamp(0.6, 1.6));
        restart_timer.restart();
    });
    timer
}

/// Refresh the 15-minute access token before it expires.
///
/// Without this, every browse/details request after the token expired hit a
/// 401 and forced the login modal even though the 30-day refresh token was
/// still valid.
pub(crate) fn install_session_keepalive(ui: &MainWindow, ctx: &AppContext) -> Rc<slint::Timer> {
    let weak = ui.as_weak();
    let ctx = ctx.clone();
    let timer = Rc::new(slint::Timer::default());
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(8 * 60),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_is_logged_in() {
                return;
            }
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let Some(session) = ctx.credential_store.get().ok().flatten() else {
                    return;
                };
                match crate::download::refresh_adult_hub_session_if_current(&ctx, &session) {
                    Ok(_) => crate::log_debug("auth: periodic token refresh ok"),
                    Err(error) => crate::log_debug(&format!(
                        "auth: periodic refresh kept the saved session: {error:?}"
                    )),
                }
            });
        },
    );
    timer
}
