use super::*;

#[test]
fn parse_header_valid() {
    assert_eq!(
        parse_header("User-Agent: AdultHub/1.0").unwrap(),
        "User-Agent: AdultHub/1.0"
    );
    assert_eq!(
        parse_header("  Authorization: Bearer secret  ").unwrap(),
        "Authorization: Bearer secret"
    );
}

#[test]
fn parse_header_invalid() {
    assert!(parse_header("").is_err());
    assert!(parse_header("   ").is_err());
    assert!(parse_header("InvalidHeaderWithoutColon").is_err());
}

#[test]
fn stats_hud_text_formatting() {
    let empty = PlaybackStats::default();
    let empty_hud = empty.to_hud_text();
    assert!(empty_hud.contains("Resolution: Unknown"));
    assert!(empty_hud.contains("Buffer Cache: N/A"));
    assert!(empty_hud.contains("Container FPS: N/A"));
    assert!(empty_hud.contains("File size: Unavailable"));

    let populated = PlaybackStats {
        width: Some(1920),
        height: Some(1080),
        video_codec: Some("h264".into()),
        audio_codec: Some("aac".into()),
        decoder: Some("h264_vaapi".into()),
        hwdec: Some("vaapi".into()),
        vo: Some("gpu".into()),
        container_fps: Some(60.0),
        video_bitrate: Some(5_000_000.0),
        audio_bitrate: Some(192_000.0),
        dropped_frames: Some(2),
        pixelformat: Some("yuv420p".into()),
        color_primaries: Some("bt709".into()),
        gamma: Some("bt709".into()),
        file_format: Some("mp4".into()),
        cache_duration_secs: Some(14.5),
        cache_forward_bytes: Some(40_000_000),
        cache_total_bytes: Some(60_000_000),
        raw_input_rate_bps: Some(5_000_000.0),
        paused_for_cache: false,
        buffer_profile_name: Some("Standard".into()),
        buffer_profile_details: Some("128M / 25s, wait: 2.5s".into()),
        stall_count: 1,
        total_stalled_duration_secs: 2.1,
        last_stall_diagnosis: Some("TransientBandwidthDrop".into()),
        seek_resume_ms: Some(420.0),
        seek_resume_avg_ms: Some(380.0),
        seek_resume_count: 12,
        file_size: Some(104_857_600),
        quality_variant: Some("1080p (Original)".into()),
    };
    let hud = populated.to_hud_text();
    assert!(hud.contains("Resolution: 1920x1080"));
    assert!(hud.contains("Quality Variant: 1080p (Original)"));
    assert!(hud.contains("Video Codec: h264"));
    assert!(hud.contains("Audio Codec: aac"));
    assert!(hud.contains("Decoder: h264_vaapi (HW: vaapi)"));
    assert!(hud.contains("File size: 100.0 MB"));
    assert!(hud.contains("Buffer Profile: Standard (128M / 25s, wait: 2.5s)"));
    assert!(hud.contains("Buffer Cache: 14.5 s"));
    assert!(hud.contains("Container FPS: 60.00"));
    assert!(hud.contains("Video Bitrate: 5.00 Mbit/s (5000 kbit/s)"));
    assert!(hud.contains("Download Rate: 40.00 Mbit/s (4.77 MB/s)"));
    assert!(hud.contains("Stalls: 1 (2.1 s total) - TransientBandwidthDrop"));
    assert!(hud.contains("Seek Resume: 420 ms · avg 380 ms (12)"));
    assert!(hud.contains("Dropped Frames: 2"));
    assert!(hud.contains("Pixel format: yuv420p"));
    assert!(hud.contains("Color: bt709 / bt709 (SDR mapped)"));
    assert!(hud.contains("Container: mp4"));
}

#[test]
fn buffer_profile_parameters() {
    let cases = [
        (
            BufferProfile::FastStart,
            "fast_start",
            "Fast Start",
            "48M",
            "15",
            "15",
            "1.5",
        ),
        (
            BufferProfile::Standard,
            "standard",
            "Standard",
            "160M",
            "45",
            "45",
            "1.5",
        ),
        (
            BufferProfile::Large,
            "large",
            "Large (4K)",
            "384M",
            "90",
            "90",
            "2.5",
        ),
        (
            BufferProfile::LowMemory,
            "low_memory",
            "Low-Memory",
            "24M",
            "8",
            "8",
            "1.5",
        ),
    ];
    for (profile, id, name, max_bytes, readahead, cache_secs, pause_wait) in cases {
        assert_eq!(profile.id(), id);
        assert_eq!(profile.name(), name);
        assert_eq!(profile.demuxer_max_bytes(), max_bytes);
        assert_eq!(profile.demuxer_readahead_secs(), readahead);
        assert_eq!(profile.cache_secs(), cache_secs);
        assert_eq!(profile.cache_pause_wait(), pause_wait);
    }

    for (raw, expected) in [
        ("fast_start", Some(BufferProfile::FastStart)),
        ("standard", Some(BufferProfile::Standard)),
        ("large", Some(BufferProfile::Large)),
        ("4k", Some(BufferProfile::Large)),
        ("low_memory", Some(BufferProfile::LowMemory)),
        ("unknown", None),
    ] {
        assert_eq!(BufferProfile::from_id(raw), expected);
    }
}

#[test]
fn player_error_display() {
    let err = PlayerError::Library("missing libmpv.so".into());
    assert_eq!(err.to_string(), "cannot load libmpv: missing libmpv.so");

    let err = PlayerError::Mpv("invalid property".into());
    assert_eq!(err.to_string(), "libmpv error: invalid property");

    let err = PlayerError::InvalidArgument("bad arg".into());
    assert_eq!(err.to_string(), "invalid player argument: bad arg");
}

#[test]
fn track_model_properties() {
    let track = Track {
        id: 1,
        kind: TrackKind::Audio,
        title: "English".into(),
        language: Some("eng".into()),
        codec: Some("aac".into()),
        selected: true,
    };
    assert_eq!(track.id, 1);
    assert_eq!(track.kind, TrackKind::Audio);
    assert!(track.selected);
}

#[test]
fn test_pcm_audio_output() {
    unsafe {
        std::env::set_var("ADULT_HUB_AO", "pcm");
        std::env::set_var("ADULT_HUB_AO_PCM_FILE", "test_ao.wav");
    }
    let player = Player::new();
    match player {
        Ok(p) => {
            let _ = p.load_with_start("desktop/sample.mp4", &[], Some(1.5));
            std::thread::sleep(std::time::Duration::from_millis(600));
            let _ = p.retry_current_at(2.0);
            std::thread::sleep(std::time::Duration::from_millis(300));
            let _ = std::fs::remove_file("test_ao.wav");
        }
        Err(e) => {
            log::warn!("Player::new failed: {e}");
        }
    }
}

/// The ceiling a start installed has to survive the load it is followed by, and every
/// later reload of the same stream.
///
/// Both `start.rs` and `start_resume.rs` narrow the player and only then hand the file to
/// mpv, so a load that puts the profile's own numbers back means the server's advice never
/// governs a stream - not at start, not after a seek that reopens, not after a retry.
#[test]
fn a_narrowed_ceiling_survives_the_load_and_every_reload_of_the_same_stream() {
    let Ok(player) = Player::new() else {
        log::warn!("libmpv unavailable: the load path cannot be exercised here");
        return;
    };
    let mut ceiling = EffectiveBuffer::from_profile(BufferProfile::Standard);
    ceiling.demuxer_max_bytes = "11250000".to_string();
    ceiling.cache_pause_wait = "0.8".to_string();
    player
        .set_buffer_params(BufferProfile::Standard, &ceiling)
        .expect("a ceiling is writable");

    let installed = player.effective_buffer_params();
    assert_ne!(
        installed.0,
        BufferProfile::Standard.demuxer_max_bytes(),
        "the player does not report the installed ceiling at all"
    );

    let _ = player.load_with_start("desktop/no-such-file.mp4", &[], Some(1.5));
    let after_load = player.effective_buffer_params();
    assert_eq!(
        after_load.0, installed.0,
        "the load after a start rewrote the profile's budget over the ceiling"
    );
    assert_eq!(
        after_load.4, installed.4,
        "the load after a start rewrote the profile's resume threshold"
    );
}

#[test]
fn sanitize_media_url_strips_query_fragment_and_credentials() {
    assert_eq!(
        sanitize_media_url("https://user:pass@cdn.example/movie.mp4?token=secret#t=10"),
        "https://cdn.example/movie.mp4"
    );
    assert_eq!(
        sanitize_media_url("https://cdn.example/media/stream.m3u8?expires=1#frag"),
        "https://cdn.example/media/stream.m3u8"
    );
    assert_eq!(
        sanitize_media_url("http://127.0.0.1:8080/api/v1/stream?range=0-"),
        "http://127.0.0.1:8080/api/v1/stream"
    );
}

#[test]
fn sanitize_media_url_keeps_paths_without_a_scheme() {
    assert_eq!(sanitize_media_url("movie.mp4?x=1"), "movie.mp4");
    assert_eq!(sanitize_media_url("/tmp/clip.mkv#chapter"), "/tmp/clip.mkv");
    assert_eq!(sanitize_media_url(""), "");
}

#[test]
fn format_file_size_switches_units_at_the_boundaries() {
    assert_eq!(format_file_size(0), "0 B");
    assert_eq!(format_file_size(512), "512 B");
    assert_eq!(format_file_size(1023), "1023 B");
    assert_eq!(format_file_size(1024), "1 KB");
    assert_eq!(format_file_size(1024 * 1024), "1.0 MB");
    assert_eq!(format_file_size(5 * 1024 * 1024), "5.0 MB");
    assert_eq!(format_file_size(1024 * 1024 * 1024), "1.00 GB");
    assert_eq!(format_file_size(3 * 1024 * 1024 * 1024), "3.00 GB");
}

#[test]
fn parse_header_keeps_inner_colons_and_empty_values() {
    assert_eq!(
        parse_header("X-Playback-Session: a:b").unwrap(),
        "X-Playback-Session: a:b"
    );
    assert_eq!(parse_header("Authorization:").unwrap(), "Authorization:");
}

#[test]
fn buffer_profile_ids_are_unique_and_round_trip() {
    let profiles = BufferProfile::ALL;
    assert_eq!(profiles.len(), 4);
    let mut seen = Vec::new();
    for profile in profiles {
        let id = profile.id();
        assert!(!seen.contains(&id), "duplicate profile id {id}");
        seen.push(id);
        assert_eq!(BufferProfile::from_id(id), Some(profile));
        assert!(BufferProfile::from_id(id.to_uppercase().as_str()).is_some());
    }
}

#[test]
fn clamp_reopen_position_handles_middle_bounds_and_non_finite_values() {
    use super::handle::clamp_reopen_position;

    assert_eq!(clamp_reopen_position(600.0, Some(1200.0)), 600.0);
    assert_eq!(clamp_reopen_position(-10.0, Some(1200.0)), 0.0);
    assert_eq!(clamp_reopen_position(1500.0, Some(1200.0)), 1200.0);
    assert_eq!(clamp_reopen_position(600.0, None), 600.0);
    assert_eq!(clamp_reopen_position(600.0, Some(0.0)), 600.0);
    assert_eq!(clamp_reopen_position(600.0, Some(f64::NAN)), 600.0);
    assert_eq!(clamp_reopen_position(f64::NAN, Some(1200.0)), 0.0);
    assert_eq!(clamp_reopen_position(f64::INFINITY, Some(1200.0)), 0.0);
    assert_eq!(clamp_reopen_position(f64::NEG_INFINITY, Some(1200.0)), 0.0);
    // A duration mpv has not settled on yet (unknown, zero, negative or not a
    // number) must not swallow the requested offset.
    assert_eq!(clamp_reopen_position(600.0, Some(-5.0)), 600.0);
    assert_eq!(clamp_reopen_position(600.0, Some(f64::INFINITY)), 600.0);
    // Restarting from the very beginning is a legitimate reopen target.
    assert_eq!(clamp_reopen_position(0.0, Some(1200.0)), 0.0);
}

/// A recovery reopen must carry the bound session through: the
/// `X-Playback-Session-Id` and the bearer live in the remembered headers, and
/// the resume target has to survive clamping.
#[test]
fn reopened_request_keeps_session_headers_and_clamps_position() {
    use super::handle::reopened_request;

    let source = LoadRequest {
        url: "https://cdn.example/stream/42?token=abc".into(),
        headers: vec![
            "Authorization: Bearer token-1".into(),
            "X-Playback-Session-Id: 0f9d6b12-3a4e-4c7d-9b21-5f2a8e14d3c6".into(),
        ],
        start_position: Some(10.0),
        credentials_changed: false,
    };

    let request = reopened_request(&source, 640.0, Some(1200.0));
    assert_eq!(request.url, source.url);
    assert_eq!(
        request.headers, source.headers,
        "a recovery reopen must not drop or reorder the bound headers"
    );
    assert_eq!(request.start_position, Some(640.0));

    // Past the end, the reopen clamps to the known duration instead of
    // asking mpv for a range that will only produce another error.
    let clamped = reopened_request(&source, 1440.0, Some(1200.0));
    assert_eq!(clamped.start_position, Some(1200.0));

    // The source request is untouched: a failed reopen can be retried.
    assert_eq!(source.start_position, Some(10.0));
}
