//! libmpv wrapper used by the desktop application.
//!
//! The crate isolates all `unsafe` interaction with libmpv; the modules under
//! `player` own the handle, the event thread and the render context, and
//! everything public is re-exported from here.

mod player;
mod sys;

pub use player::*;
