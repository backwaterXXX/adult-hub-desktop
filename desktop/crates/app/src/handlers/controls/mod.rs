//! Player controls: transport, sources, options, downloads, queue and fullscreen.

mod display;
mod downloads;
mod fullscreen;
mod options;
mod playback_controls;
mod queue;
mod sources;

use crate::MainWindow;
use crate::context::AppContext;

use display::install_display_handlers;
use downloads::install_download_handlers;
use options::install_playback_option_handlers;
use playback_controls::install_playback_transport_handlers;
pub(crate) use playback_controls::poll_pending_seek;
use sources::install_media_source_handlers;

pub const ASPECTS: [(Option<&str>, &str); 4] = [
    (None, "Auto"),
    (Some("16:9"), "16:9"),
    (Some("4:3"), "4:3"),
    (Some("2.35:1"), "2.35:1"),
];

pub fn install_controls(ui: &MainWindow, ctx: &AppContext) {
    install_playback_transport_handlers(ui, ctx);
    install_media_source_handlers(ui, ctx);
    install_display_handlers(ui, ctx);
    install_playback_option_handlers(ui, ctx);
    install_download_handlers(ui, ctx);
}

pub use fullscreen::install_fullscreen;
