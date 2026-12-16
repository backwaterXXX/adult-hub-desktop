//! Starting a download from a catalog item.

use super::manager::DownloadManager;
use adult_hub_client::TvItem;
use std::path::PathBuf;
use std::sync::Arc;

/// Background media item downloader - adds task to sequential queue
pub fn start_item_download(
    ctx: &crate::context::AppContext,
    item: &TvItem,
    target_path: PathBuf,
    manager: Arc<DownloadManager>,
) {
    let rendition_id = {
        let is_playing = ctx
            .playback
            .current_playing_item
            .lock()
            .ok()
            .and_then(|opt| opt.as_ref().map(|it| it.id == item.id))
            .unwrap_or(false);
        if is_playing {
            ctx.playback
                .active_quality_id
                .lock()
                .ok()
                .map(|q| q.clone())
                .filter(|q| !q.is_empty() && q != "original")
        } else {
            None
        }
    };
    start_item_download_with_rendition(ctx, item, target_path, manager, rendition_id);
}

pub fn start_item_download_with_rendition(
    ctx: &crate::context::AppContext,
    item: &TvItem,
    target_path: PathBuf,
    manager: Arc<DownloadManager>,
    rendition_id: Option<String>,
) {
    manager.enqueue_task_with_rendition(ctx, item, target_path, rendition_id);
}

pub(crate) fn safe_error_category(err: &adult_hub_client::AdultHubError) -> &'static str {
    match err {
        adult_hub_client::AdultHubError::Unauthorized { .. } => "Unauthorized",
        adult_hub_client::AdultHubError::RateLimited(_) => "RateLimited",
        adult_hub_client::AdultHubError::NotFound(_) => "NotFound",
        adult_hub_client::AdultHubError::LegacyAdminRedirect { .. } => "LegacyAdminRedirect",
        adult_hub_client::AdultHubError::Conflict(_) => "Conflict",
        adult_hub_client::AdultHubError::PayloadTooLarge { .. } => "PayloadTooLarge",
        adult_hub_client::AdultHubError::Api { .. } => "Api",
        adult_hub_client::AdultHubError::InvalidUrl(_) => "InvalidUrl",
        adult_hub_client::AdultHubError::OriginMismatch { .. } => "OriginMismatch",
        adult_hub_client::AdultHubError::Io(_) => "Io",
        adult_hub_client::AdultHubError::Http(_) => "Http",
        adult_hub_client::AdultHubError::Serialization(_) => "Serialization",
    }
}
