//! Time, URL and subtitle formatting for the player UI.

use adult_hub_client::TvItem;
use std::path::Path;

pub fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0:00".to_owned();
    }
    let total = seconds.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub fn resolve_media_input(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed == "sample.mp4" || trimmed == "sample" {
        return crate::options::resolve_sample_media();
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("rtsp://")
        || trimmed.starts_with("rtmp://")
        || trimmed.starts_with("file://")
    {
        return trimmed.to_owned();
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return trimmed.to_owned();
    }
    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        let candidate = directory.join(path);
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    trimmed.to_owned()
}

/// Save the current item's final position and release playback when leaving the player screen.
pub fn format_player_subtitle(item: &TvItem) -> String {
    let mut parts = Vec::new();
    if let Some(ticks) = item.runtime_ticks {
        let secs = (ticks / 10_000_000) as f64;
        if secs > 0.0 {
            parts.push(format_time(secs));
        }
    }
    if let Some(year) = item.year {
        parts.push(year.to_string());
    }
    if let Some(studio) = item.studios.first() {
        if !studio.trim().is_empty() {
            parts.push(studio.clone());
        }
    } else if let Some(provider) = &item.source_provider {
        if !provider.trim().is_empty() {
            parts.push(provider.clone());
        }
    }
    if let (Some(w), Some(h)) = (item.width, item.height) {
        if h >= 2160 {
            parts.push("4K".to_string());
        } else if h >= 1080 {
            parts.push("1080p".to_string());
        } else if h >= 720 {
            parts.push("720p".to_string());
        } else if h > 0 {
            parts.push(format!("{w}x{h}"));
        }
    }
    parts.join(" • ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_time_various_durations() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(-10.0), "0:00");
        assert_eq!(format_time(f64::NAN), "0:00");
        assert_eq!(format_time(f64::INFINITY), "0:00");
        assert_eq!(format_time(9.0), "0:09");
        assert_eq!(format_time(65.0), "1:05");
        assert_eq!(format_time(599.0), "9:59");
        assert_eq!(format_time(3600.0), "1:00:00");
        assert_eq!(format_time(3665.0), "1:01:05");
    }

    #[test]
    fn resolve_media_input_urls() {
        assert_eq!(
            resolve_media_input("https://server.local/media/1.mp4"),
            "https://server.local/media/1.mp4"
        );
        assert_eq!(
            resolve_media_input("http://server.local/stream.m3u8"),
            "http://server.local/stream.m3u8"
        );
        assert_eq!(
            resolve_media_input("file:///var/media/sample.mp4"),
            "file:///var/media/sample.mp4"
        );
        assert_eq!(
            resolve_media_input("/opt/media/video.mp4"),
            "/opt/media/video.mp4"
        );
    }
}
