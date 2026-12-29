//! Playback: resolving a catalogue row into a stream, driving mpv and the player UI.
//!
//! The `pub use` block below is the module's API: the rest of the crate keeps importing
//! every item through `crate::playback::…`.

mod buffer_ceiling;
mod descriptor;
mod dialogs;
mod end_screen;
mod errors;
mod load;
mod quality;
mod quality_report;
mod seek;
mod start;
mod start_resume;
mod state;
mod text;
mod texture;
mod watch_time;

pub use descriptor::resolve_adult_hub_stream_target;
pub(crate) use descriptor::{remap_stale_catalog_item, resolve_playback_descriptor};
pub use dialogs::{export_file_dialog, pick_config_file, pick_media_file};
pub use end_screen::show_finished_playback;
pub(crate) use errors::show_session_expired_prompt;
pub use errors::{format_safe_adult_hub_error, show_error, show_playback_error};
pub use load::{load_media, stop_active_playback_for_navigation};
pub use quality::switch_video_quality;
pub(crate) use quality_report::{PlaybackQualitySink, report_session_quality};
pub(crate) use seek::{QuietOutcome, SEEK_TRAILING_QUIET_MS, SeekCoordinator};
pub use start::{start_item_playback, start_item_playback_ctx};
pub(crate) use start_resume::start_handoff;
pub use start_resume::start_item_playback_with_resume_ctx;
pub(crate) use state::creditable_position;
pub use text::format_time;
pub use texture::{stats_text, update_texture_size};
pub(crate) use watch_time::{WatchInput, WatchTimeline};
