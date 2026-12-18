//! Phash (video matching) coordinator and the pieces a job is built from.

mod budget;
mod coordinator;
mod ids;
mod inputs;
mod jobs;
mod status;

pub use coordinator::PhashCoordinator;
pub use ids::{adult_hub_video_id, canonical_telegram_id};
pub use status::PhashUiStatus;

#[cfg(test)]
pub(crate) use inputs::resolve_phash_duration_us;
#[cfg(test)]
pub(crate) use status::{is_terminal_state, status_key};

#[cfg(test)]
mod tests;
