//! Window-level plumbing: geometry persistence and native event handling.

pub(crate) mod events;
mod geometry;

pub(crate) use events::{
    install_card_zoom_persistence, install_session_keepalive, install_window_close_handler,
    install_window_event_filter,
};
