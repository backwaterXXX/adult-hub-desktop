//! The item detail screen: opening it, its fields, its actions and the background probes.

mod actions;
mod artwork;
mod media_probe;
mod open;
mod overview;
mod performers;
mod playback_actions;
mod related;
mod render;

use crate::MainWindow;
use crate::context::AppContext;

use actions::{install_detail_flag_handlers, install_detail_profile_handlers};
use open::{
    install_detail_close_handler, install_detail_link_handlers, install_open_item_detail_handler,
};
use playback_actions::install_detail_playback_handlers;

pub fn install_stage6_handlers(ui: &MainWindow, ctx: &AppContext) {
    install_detail_link_handlers(ui);
    install_open_item_detail_handler(ui, ctx);
    install_detail_close_handler(ui, ctx);
    install_detail_flag_handlers(ui, ctx);
    install_detail_playback_handlers(ui, ctx);
    install_detail_profile_handlers(ui);
}

pub(crate) use media_probe::probe_remote_media_size_detailed;
