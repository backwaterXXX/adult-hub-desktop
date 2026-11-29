//! Speed, remaining time and transferred bytes as the download list shows them.

/// Format human-readable download speed
pub fn format_download_speed(speed_bps: f64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * KB;
    if speed_bps >= MB {
        format!("{:.1} MB/s", speed_bps / MB)
    } else if speed_bps >= KB {
        format!("{:.0} KB/s", speed_bps / KB)
    } else if speed_bps > 0.0 {
        format!("{:.0} B/s", speed_bps)
    } else {
        String::new()
    }
}

/// Format ETA (estimated time remaining) in English
pub fn format_download_eta(remaining_bytes: u64, speed_bps: f64) -> Option<String> {
    if speed_bps < 1024.0 || remaining_bytes == 0 {
        return None;
    }
    let total_secs = (remaining_bytes as f64 / speed_bps).round() as u64;
    if total_secs < 60 {
        Some(format!("{}s remaining", total_secs))
    } else if total_secs < 3600 {
        Some(format!(
            "{}m {}s remaining",
            total_secs / 60,
            total_secs % 60
        ))
    } else {
        Some(format!(
            "{}h {}m remaining",
            total_secs / 3600,
            (total_secs % 3600) / 60
        ))
    }
}

/// Format bytes helper
pub fn format_download_bytes(bytes: u64, total: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * MB;

    let b = bytes as f64;
    if total > 0 {
        let t = total as f64;
        if t >= GB {
            format!("{:.2} GB / {:.2} GB", b / GB, t / GB)
        } else {
            format!("{:.1} MB / {:.1} MB", b / MB, t / MB)
        }
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.1} MB", b / MB)
    }
}
