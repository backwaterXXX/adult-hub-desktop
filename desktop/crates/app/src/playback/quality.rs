//! Quality variants of the item that is playing.

use crate::MainWindow;
use crate::context::AppContext;
use slint::ComponentHandle;

use super::descriptor::{
    current_playback_session, rendition_bitrate_bps, resolve_adult_hub_stream_target,
    stream_headers_for_opening,
};
use super::errors::format_safe_adult_hub_error;
use super::text::resolve_media_input;

pub fn normalize_codec_name(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    match lower.as_str() {
        "h264" | "avc" | "avc1" | "x264" | "h.264" => "H.264".to_string(),
        "hevc" | "h265" | "x265" | "hev1" | "hvc1" | "h.265" => "HEVC".to_string(),
        "av1" | "av01" => "AV1".to_string(),
        "vp9" | "vp09" => "VP9".to_string(),
        "vp8" => "VP8".to_string(),
        "" => String::new(),
        other => other.to_uppercase(),
    }
}

pub fn format_variant_options(
    variants: &[adult_hub_client::VideoVariantDto],
    active_id: &str,
) -> Vec<crate::VideoQualityOption> {
    use std::collections::HashMap;
    let mut height_counts: HashMap<Option<u32>, usize> = HashMap::new();
    for v in variants {
        *height_counts.entry(v.height).or_insert(0) += 1;
    }

    variants
        .iter()
        .map(|v| {
            let has_duplicate = height_counts.get(&v.height).copied().unwrap_or(0) > 1;
            let label = v.display_label(has_duplicate);
            let res = v.resolution_label();
            let codec_norm = v
                .codec
                .as_deref()
                .map(normalize_codec_name)
                .unwrap_or_default();
            let size_text = v
                .file_size
                .map(adult_hub_client::format_media_size)
                .unwrap_or_default();
            let is_selected = v.id == active_id;

            crate::VideoQualityOption {
                id: v.id.clone().into(),
                label: label.into(),
                resolution: res.into(),
                details: codec_norm.clone().into(),
                codec: codec_norm.into(),
                size_text: size_text.into(),
                is_original: v.is_original,
                is_selected,
            }
        })
        .collect()
}

pub fn update_slint_quality_options(ui: &MainWindow, options: &[crate::VideoQualityOption]) {
    let model = std::rc::Rc::new(slint::VecModel::from(options.to_vec()));
    ui.set_player_quality_options(model.into());
}

pub fn switch_video_quality(ui: &MainWindow, ctx: &AppContext, target_variant_id: String) {
    let Some(player) = ctx.player.clone() else {
        return;
    };
    let current_variant = ctx
        .playback
        .active_quality_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if current_variant == target_variant_id {
        return;
    }
    if ui.get_is_changing_quality() {
        return;
    }

    let item = ctx
        .playback
        .current_playing_item
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(item) = item else {
        return;
    };

    // Capture complete player state before touching or preparing new stream
    let current_pos_secs = player.position().unwrap_or(0.0);
    let was_paused = player.is_paused();
    let current_volume = player.volume().unwrap_or(100.0);
    let was_muted = player.is_muted();
    let current_speed = player.get_f64("speed").unwrap_or(1.0);
    let previous_stream_url = ui.get_url_text().to_string();

    ui.set_player_quality_panel_open(false);
    ui.set_player_quality_subpage_open(false);
    ui.set_player_more_controls_visible(false);
    ui.set_player_volume_flyout_open(false);
    ui.set_download_panel_open(false);
    ui.set_is_changing_quality(true);
    ui.set_player_loading_message("Changing playback source or quality…".into());

    let quality_req_id = ctx.session_ctrl.next_request_id();
    let weak_ui = ui.as_weak();
    let ctx_clone = ctx.clone();
    let headers = ctx.headers.clone();
    let player_clone = player.clone();

    std::thread::spawn(move || {
        let session = ctx_clone.credential_store.get().ok().flatten();
        let mut quality_headers = Vec::new();
        // The incoming rendition's own bitrate, read off the descriptor this switch
        // already fetched: the ceiling is a byte count, so it is priced here rather than
        // in a second round trip. `None` when the server reported no size for it.
        let mut rendition_bitrate: Option<f64> = None;
        let item_id = item.id.clone();

        let resolution_result = {
            let Some(session) = session.as_ref() else {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_ui.upgrade() {
                        if !ctx_clone.session_ctrl.is_request_current(quality_req_id) {
                            return;
                        }
                        ui.set_is_changing_quality(false);
                        ui.set_toast_message("Session expired. Please reconnect.".into());
                        ui.set_toast_type("warning".into());
                        ui.set_toast_action_text("Sign In".into());
                        ui.set_toast_visible(true);
                    }
                });
                return;
            };
            let client = match adult_hub_client::AdultHubClient::new(&session.server_url) {
                Ok(c) => c.with_token(&session.access_token),
                Err(e) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_ui.upgrade() {
                            if !ctx_clone.session_ctrl.is_request_current(quality_req_id) {
                                return;
                            }
                            ui.set_is_changing_quality(false);
                            ui.set_toast_message(
                                format!("Could not change source or quality: {e}").into(),
                            );
                            ui.set_toast_type("error".into());
                            ui.set_toast_action_text("".into());
                            ui.set_toast_visible(true);
                        }
                    });
                    return;
                }
            };
            let descriptor = match client.get_playback_descriptor_with_sources(&item.id, true) {
                Ok(d) => d,
                Err(e) => {
                    let safe_msg = format!(
                        "Could not change source or quality: {}",
                        format_safe_adult_hub_error(&e)
                    );
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_ui.upgrade() {
                            if !ctx_clone.session_ctrl.is_request_current(quality_req_id) {
                                return;
                            }
                            ui.set_is_changing_quality(false);
                            ui.set_toast_message(safe_msg.into());
                            ui.set_toast_type("error".into());
                            ui.set_toast_action_text("".into());
                            ui.set_toast_visible(true);
                        }
                    });
                    return;
                }
            };
            match resolve_adult_hub_stream_target(&client, &descriptor, Some(&target_variant_id)) {
                Ok((url, method, req_headers)) => {
                    // A rendition switch is the same opening at a different bitrate: it
                    // reopens the stream under the session the start named, so the windows the
                    // viewer abandons while switching are the ones the resolver can retire.
                    quality_headers = stream_headers_for_opening(
                        &headers,
                        &req_headers,
                        current_playback_session().as_deref(),
                    );
                    rendition_bitrate = rendition_bitrate_bps(&descriptor, &target_variant_id);
                    Ok((url, method))
                }
                Err(e) => Err(e),
            }
        };

        match resolution_result {
            Ok((new_stream_url, _play_method)) => {
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak_ui.upgrade() else { return };
                    if !ctx_clone.session_ctrl.is_request_current(quality_req_id) {
                        return;
                    }

                    // Fresh position right before load
                    let target_pos = player_clone.position().unwrap_or(current_pos_secs);
                    *ctx_clone
                        .playback
                        .pending_resume_position
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = if target_pos > 0.0 {
                        Some(target_pos)
                    } else {
                        None
                    };

                    // The ceiling installed for the previous rendition is priced at its
                    // bitrate, so it is dropped here - and re-priced for this rendition
                    // before the file is handed to mpv, because a load keeps whatever the
                    // player was last told. The new stream then starts under its own
                    // ceiling, not under a stale one or under none at all.
                    super::buffer_ceiling::retire_applied_ceiling(&player_clone);
                    super::buffer_ceiling::reprice_ceiling_for_rendition(
                        &player_clone,
                        &item_id,
                        rendition_bitrate,
                    );

                    let path = resolve_media_input(&new_stream_url);
                    if let Err(e) =
                        player_clone.load_with_start(&path, &quality_headers, Some(target_pos))
                    {
                        crate::diagnostics::GLOBAL_LOG
                            .e("Player", &format!("Quality load failed: {e}"));
                        // Attempt fallback to previous URL to preserve working source
                        // The fallback plays the outgoing rendition, so the ceiling that
                        // was just priced for the target has to go back as well.
                        super::buffer_ceiling::retire_applied_ceiling(&player_clone);
                        let _ = player_clone.load_with_start(
                            &resolve_media_input(&previous_stream_url),
                            &quality_headers,
                            Some(target_pos),
                        );
                        let _ = player_clone.set_pause(was_paused);
                        ui.set_is_changing_quality(false);
                        ui.set_toast_message(
                            "Failed to switch quality, keeping current stream".into(),
                        );
                        ui.set_toast_type("error".into());
                        ui.set_toast_visible(true);
                        return;
                    }

                    let _ = player_clone.set_speed(current_speed);
                    let _ = player_clone.set_volume(current_volume);
                    let _ = player_clone.set_muted(was_muted);
                    let _ = player_clone.set_pause(was_paused);
                    ui.set_playing(!was_paused);
                    ui.set_url_text(new_stream_url.into());

                    *ctx_clone
                        .playback
                        .active_quality_id
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        target_variant_id.clone();
                    ui.set_player_selected_quality_id(target_variant_id.clone().into());

                    let variants = ctx_clone
                        .playback
                        .current_video_variants
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    let opts = format_variant_options(&variants, &target_variant_id);
                    let active_label = opts
                        .iter()
                        .find(|o| o.id == target_variant_id)
                        .map(|o| o.label.to_string())
                        .unwrap_or_else(|| target_variant_id.clone());

                    ui.set_player_selected_quality_label(active_label.clone().into());
                    player_clone.set_quality_variant(Some(active_label));
                    update_slint_quality_options(&ui, &opts);
                });
            }
            Err(err) => {
                crate::diagnostics::GLOBAL_LOG
                    .w("Player", &format!("Quality resolution error: {err}"));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak_ui.upgrade() else { return };
                    if !ctx_clone.session_ctrl.is_request_current(quality_req_id) {
                        return;
                    }
                    ui.set_is_changing_quality(false);
                    ui.set_toast_message(
                        format!("Could not change source or quality: {err}").into(),
                    );
                    ui.set_toast_type("error".into());
                    ui.set_toast_visible(true);
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use adult_hub_client::VideoVariantDto;

    #[test]
    fn format_variant_options_distinct_resolutions() {
        let variants = vec![
            VideoVariantDto {
                id: "original".into(),
                source_label: None,
                is_original: true,
                width: Some(3840),
                height: Some(2160),
                codec: Some("hevc".into()),
                mime_type: Some("video/mp4".into()),
                file_size: Some(4_000_000_000),
                duration: Some(100.0),
                bitrate: None,
                estimated_average_bitrate: Some(320_000_000),
            },
            VideoVariantDto {
                id: "alt_1080".into(),
                source_label: None,
                is_original: false,
                width: Some(1920),
                height: Some(1080),
                codec: Some("h264".into()),
                mime_type: Some("video/mp4".into()),
                file_size: Some(1_000_000_000),
                duration: Some(100.0),
                bitrate: None,
                estimated_average_bitrate: Some(80_000_000),
            },
            VideoVariantDto {
                id: "alt_720".into(),
                source_label: None,
                is_original: false,
                width: Some(1280),
                height: Some(720),
                codec: Some("h264".into()),
                mime_type: Some("video/mp4".into()),
                file_size: Some(500_000_000),
                duration: Some(100.0),
                bitrate: None,
                estimated_average_bitrate: Some(40_000_000),
            },
        ];

        let opts = format_variant_options(&variants, "alt_1080");
        assert_eq!(opts.len(), 3);

        // 4K Original
        assert_eq!(opts[0].id, "original");
        assert!(opts[0].label.contains("4K"));
        assert!(opts[0].label.contains("Original"));
        assert!(!opts[0].is_selected);
        assert!(opts[0].is_original);

        // 1080p
        assert_eq!(opts[1].id, "alt_1080");
        assert!(opts[1].label.contains("1080p"));
        assert!(opts[1].is_selected);
        assert!(!opts[1].is_original);

        // 720p
        assert_eq!(opts[2].id, "alt_720");
        assert!(opts[2].label.contains("720p"));
        assert!(!opts[2].is_selected);
    }

    #[test]
    fn format_variant_options_duplicate_resolutions_differentiates_codecs_and_size() {
        let variants = vec![
            VideoVariantDto {
                id: "original".into(),
                source_label: None,
                is_original: true,
                width: Some(1920),
                height: Some(1080),
                codec: Some("h264".into()),
                mime_type: Some("video/mp4".into()),
                file_size: Some(2_000_000_000),
                duration: Some(100.0),
                bitrate: None,
                estimated_average_bitrate: None,
            },
            VideoVariantDto {
                id: "alt_hevc".into(),
                source_label: None,
                is_original: false,
                width: Some(1920),
                height: Some(1080),
                codec: Some("hevc".into()),
                mime_type: Some("video/mp4".into()),
                file_size: Some(900_000_000),
                duration: Some(100.0),
                bitrate: None,
                estimated_average_bitrate: None,
            },
        ];

        let opts = format_variant_options(&variants, "original");
        assert_eq!(opts.len(), 2);

        // Original 1080p with duplicate resolution must mention H264 and size
        assert!(opts[0].label.contains("Original"));
        assert!(opts[0].label.contains("H264"));
        assert_eq!(opts[0].codec, "H.264");
        assert!(opts[0].is_selected);

        // Alt 1080p must mention HEVC
        assert!(opts[1].label.contains("HEVC"));
        assert_eq!(opts[1].codec, "HEVC");
        assert!(!opts[1].is_selected);
    }

    #[test]
    fn test_normalize_codec_name() {
        assert_eq!(normalize_codec_name("h264"), "H.264");
        assert_eq!(normalize_codec_name("avc1"), "H.264");
        assert_eq!(normalize_codec_name("hevc"), "HEVC");
        assert_eq!(normalize_codec_name("h265"), "HEVC");
        assert_eq!(normalize_codec_name("av1"), "AV1");
        assert_eq!(normalize_codec_name("av01"), "AV1");
        assert_eq!(normalize_codec_name("vp9"), "VP9");
        assert_eq!(normalize_codec_name(""), "");
    }
}
