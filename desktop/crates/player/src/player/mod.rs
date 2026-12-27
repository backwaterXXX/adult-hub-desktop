//! libmpv wrapper used by the desktop application.
//!
//! The crate isolates all `unsafe` interaction with libmpv:
//!
//! - `Player` owns the mpv core handle and an event thread. Client API calls
//!   are thread-safe, so commands may be issued from the UI thread.
//! - `RenderContext` owns the OpenGL render context. It must be created,
//!   used and freed on the UI thread while the platform OpenGL context is
//!   current.
//!
//! libmpv is loaded dynamically so a missing `libmpv-2.dll` / `libmpv.so.2`
//! produces an actionable error instead of a loader failure before `main`.

mod buffer;
mod buffer_advice;
mod errors;
mod events;
mod handle;
mod mpv_api;
mod properties;
mod render;
mod stats;
mod url;

pub use buffer::BufferProfile;
pub use buffer_advice::{BufferAdvice, EffectiveBuffer};
pub use errors::{PlayerError, Result};
pub use events::PlayerEvent;
pub use handle::{Player, Track, TrackKind};
pub use render::{ProcAddressFn, RenderContext};
pub use stats::{PlaybackStats, SeekResumeSummary, StallSummary, format_file_size};
pub use url::{LoadRequest, parse_header, sanitize_media_url};

pub const CLIENT_API_VERSION: u64 = 2 << 16;

#[cfg(test)]
mod buffer_sim;
#[cfg(test)]
mod tests;
