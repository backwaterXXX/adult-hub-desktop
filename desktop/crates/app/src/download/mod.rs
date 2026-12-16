//! Background video downloader integrated with Adult Hub Desktop.

mod ffmpeg;
mod manager;
mod opening;
mod paths;
mod progress;
mod save_dialog;
mod session;
mod start;
mod stream;
mod task;

pub(crate) use ffmpeg::{ffmpeg_hls_args, is_ffmpeg_available};
pub(crate) use manager::DownloadManager;
pub(crate) use opening::{open_file, open_folder_in_explorer};
#[cfg(test)]
pub(crate) use paths::sanitize_filename;
pub(crate) use paths::{build_suggested_filename, resolve_unique_path};
pub(crate) use progress::{format_download_bytes, format_download_eta, format_download_speed};
pub(crate) use save_dialog::prompt_save_file_destination;
#[cfg(test)]
pub(crate) use session::RefreshSessionError;
pub(crate) use session::{refresh_adult_hub_session_if_current, same_session_account};
#[cfg(test)]
pub(crate) use start::safe_error_category;
pub(crate) use start::{start_item_download, start_item_download_with_rendition};
pub(crate) use stream::normalize_container_extension;
pub(crate) use task::DownloadStatus;
#[cfg(test)]
pub(crate) use task::DownloadTask;

#[cfg(test)]
mod tests;
