use crate::{MainWindow, context::AppContext, playback};
use adult_hub_client::{AdultHubClient, TvItem};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

struct Pending {
    id: String,
    playback_request: u64,
    deadline: Instant,
    result: Option<bool>,
}

pub(crate) fn install(ui: &MainWindow, ctx: &AppContext) -> Rc<slint::Timer> {
    let weak = ui.as_weak();
    let ctx = ctx.clone();
    let timer = Rc::new(slint::Timer::default());
    let in_flight = Arc::new(AtomicBool::new(false));
    let pending = Arc::new(Mutex::new(None::<Pending>));
    let last_poll = Cell::new(None::<Instant>);
    let enabled_owner = RefCell::new(None::<(String, String)>);
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|host| !host.is_empty())
        .map_or_else(
            || "Adult Hub Desktop".into(),
            |host| {
                format!("Desktop · {host}")
                    .chars()
                    .take(80)
                    .collect::<String>()
            },
        );

    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let session = ctx.credential_store.get().ok().flatten();
            if !ui.get_is_logged_in() {
                ui.set_handoff_enabled(false);
            }
            let owner = session
                .as_ref()
                .map(|s| (s.server_url.clone(), s.user_id.clone()));
            if enabled_owner.borrow().is_some() && *enabled_owner.borrow() != owner {
                ui.set_handoff_enabled(false);
                enabled_owner.replace(None);
                pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
            }
            let Some(session) = session else { return };

            if in_flight.load(Ordering::Acquire) {
                return;
            }
            let enabled = ui.get_handoff_enabled();
            let was_enabled = enabled_owner.borrow().is_some();
            if !enabled && !was_enabled {
                return;
            }
            if enabled {
                enabled_owner.replace(owner);
            }

            let busy = ui.get_active_screen() == "player";
            let ack = {
                let mut slot = pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let result = slot.as_ref().and_then(|command| {
                    if let Some(result) = command.result {
                        return Some(result);
                    }
                    let current = ctx
                        .session_ctrl
                        .is_request_current(command.playback_request);
                    if !enabled
                        || !current
                        || !busy
                        || ui.get_player_state() == "failed"
                        || Instant::now() >= command.deadline
                    {
                        Some(false)
                    } else if ui.get_playing() && ui.get_player_media_loaded() {
                        Some(true)
                    } else {
                        None
                    }
                });
                if let (Some(started), Some(command)) = (result, slot.as_mut()) {
                    command.result = Some(started);
                    Some((
                        command.id.clone(),
                        started,
                        command.deadline + Duration::from_secs(8),
                    ))
                } else {
                    None
                }
            };

            if enabled
                && ack.is_none()
                && last_poll
                    .get()
                    .is_some_and(|time| time.elapsed() < Duration::from_secs(4))
            {
                return;
            }
            last_poll.set(enabled.then(Instant::now));
            if !enabled && ack.is_none() {
                enabled_owner.replace(None);
            }
            in_flight.store(true, Ordering::Release);
            let in_flight = in_flight.clone();
            let pending = pending.clone();
            let weak = weak.clone();
            let ctx = ctx.clone();
            let name = name.clone();
            std::thread::spawn(move || {
                let finish = in_flight.clone();
                let _ = (|| -> Result<(), ()> {
                    let client = AdultHubClient::new(&session.server_url)
                        .map_err(|_| ())?
                        .with_token(&session.access_token);
                    if let Some((id, started, expires)) = ack {
                        if client.set_handoff_status(&id, started).is_err()
                            && Instant::now() < expires
                        {
                            return Err(());
                        }
                        let mut slot = pending
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if slot.as_ref().is_some_and(|command| command.id == id) {
                            slot.take();
                        }
                    }
                    if !enabled {
                        let _ = client.stop_receiving_playback();
                        return Ok(());
                    }
                    let Some(command) = client.receive_playback(&name, busy).map_err(|_| ())?
                    else {
                        return Ok(());
                    };
                    let deadline = Instant::now() + Duration::from_secs(30);
                    let Ok(item) = client.get_catalog_video_detail(&command.video_id) else {
                        let _ = client.set_handoff_status(&command.id, false);
                        return Ok(());
                    };
                    slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else { return };
                        let account_matches = ctx
                            .credential_store
                            .get()
                            .ok()
                            .flatten()
                            .is_some_and(|current| {
                                current.user_id == session.user_id
                                    && current.server_url == session.server_url
                            });
                        if !ui.get_handoff_enabled()
                            || !ui.get_is_logged_in()
                            || !account_matches
                            || ui.get_active_screen() == "player"
                            || Instant::now() >= deadline
                        {
                            std::thread::spawn(move || {
                                let _ = client.set_handoff_status(&command.id, false);
                            });
                            return;
                        }
                        playback::start_handoff(
                            &ui,
                            &ctx,
                            TvItem::from(item),
                            command.position_seconds,
                        );
                        *pending
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Pending {
                            id: command.id,
                            playback_request: ctx.session_ctrl.current_request_id(),
                            deadline,
                            result: None,
                        });
                    })
                    .map_err(|_| ())
                })();
                finish.store(false, Ordering::Release);
            });
        },
    );
    timer
}
