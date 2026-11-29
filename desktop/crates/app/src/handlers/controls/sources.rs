//! Loading a URL, a file or the bundled sample into the player.

use crate::MainWindow;
use crate::catalog::sample_catalog_tv_items;
use crate::context::AppContext;
use crate::playback::pick_media_file;
use crate::playback::show_error;
use adult_hub_client::TvItem;
use slint::ComponentHandle;
use std::path::Path;

/// Loading a URL, the sample clip or a local file.
pub(super) fn install_media_source_handlers(ui: &MainWindow, ctx: &AppContext) {
    {
        let weak = ui.as_weak();
        let ctx_play = ctx.clone();
        ui.on_load_url(move |text| {
            let Some(ui) = weak.upgrade() else { return };
            let text = text.to_string();
            if text.trim().is_empty() {
                show_error(&ui, "Enter a media URL or file path first");
                return;
            }
            let item_id = if text.starts_with("telegram:") {
                text.clone()
            } else {
                format!("direct:{text}")
            };
            let custom_item = TvItem {
                id: item_id,
                title: Path::new(&text)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Media".into()),
                overview: None,
                year: None,
                runtime_ticks: None,
                genres: vec![],
                tags: vec![],
                studios: vec![],
                people: vec![],
                primary_image_tag: None,
                backdrop_image_tag: None,
                thumb_image_tag: None,
                child_count: None,
                is_favorite: false,
                playback_position_ticks: 0,
                played_percentage: None,
                is_played: false,
                provider_video_id: if text.starts_with("telegram:") {
                    Some(text.replace("telegram:", ""))
                } else {
                    None
                },
                source_provider: text.starts_with("telegram:").then(|| "telegram".into()),
                media_source_id: None,
                container: None,
                file_size_bytes: None,
                is_placeholder_source: false,
                width: None,
                height: None,
                community_rating: None,
            };
            crate::playback::start_item_playback_with_resume_ctx(&ui, &ctx_play, custom_item, None);
        });
    }

    {
        let weak = ui.as_weak();
        let ctx_sample = ctx.clone();
        ui.on_load_sample(move || {
            let Some(ui) = weak.upgrade() else { return };
            let sample_item = sample_catalog_tv_items()[0].clone();
            crate::playback::start_item_playback_with_resume_ctx(
                &ui,
                &ctx_sample,
                sample_item,
                None,
            );
        });
    }

    {
        let weak = ui.as_weak();
        let ctx_file = ctx.clone();
        ui.on_open_file(move || {
            let Some(ui) = weak.upgrade() else { return };
            match pick_media_file() {
                Some(path) => {
                    let local_item = TvItem {
                        id: format!("direct:{path}"),
                        title: Path::new(&path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Local Video".into()),
                        overview: None,
                        year: None,
                        runtime_ticks: None,
                        genres: vec![],
                        tags: vec![],
                        studios: vec![],
                        people: vec![],
                        primary_image_tag: None,
                        backdrop_image_tag: None,
                        thumb_image_tag: None,
                        child_count: None,
                        is_favorite: false,
                        playback_position_ticks: 0,
                        played_percentage: None,
                        is_played: false,
                        provider_video_id: None,
                        source_provider: None,
                        media_source_id: None,
                        container: None,
                        file_size_bytes: None,
                        is_placeholder_source: false,
                        width: None,
                        height: None,
                        community_rating: None,
                    };
                    crate::playback::start_item_playback_with_resume_ctx(
                        &ui, &ctx_file, local_item, None,
                    );
                }
                None => {
                    if !cfg!(windows) {
                        ui.set_status(
                            "Native file dialog is only enabled in the Windows prototype; \
                             enter a path or URL instead."
                                .into(),
                        );
                        ui.set_status_color(slint::Color::from_rgb_u8(154, 160, 180));
                    }
                }
            }
        });
    }
}
