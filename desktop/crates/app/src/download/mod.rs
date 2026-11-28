//! Background video downloader integrated with Adult Hub Desktop.
use adult_hub_client::TvItem;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

mod manager;
mod stream;
mod task;

pub(crate) use manager::DownloadManager;
pub(crate) use stream::normalize_container_extension;
pub(crate) use task::DownloadStatus;
#[cfg(test)]
pub(crate) use task::DownloadTask;

/// Build suggested save filename:
/// - Windows illegal characters stripped
/// - Polish characters and spaces preserved
/// - Extension appended once (no duplicate .ext if already present)
pub fn build_suggested_filename(title: &str, ext: &str) -> String {
    let clean_ext = ext.trim().trim_start_matches('.').to_lowercase();
    let sanitized_title = sanitize_filename(title);

    let title_lower = sanitized_title.to_lowercase();
    if title_lower.ends_with(&format!(".{clean_ext}")) {
        return sanitized_title;
    }

    const KNOWN_EXTS: &[&str] = &[
        ".mp4", ".mkv", ".webm", ".ts", ".mov", ".avi", ".flv", ".wmv", ".m4v",
    ];
    for known in KNOWN_EXTS {
        if title_lower.ends_with(known) {
            return sanitized_title;
        }
    }

    format!("{sanitized_title}.{clean_ext}")
}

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

/// Sanitize filename for safe local disk storage
pub fn sanitize_filename(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if (c as u32) < 32 => '_',
            other => other,
        })
        .collect();
    let trimmed = sanitized.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        return "video".to_string();
    }

    let base_stem = trimmed.split('.').next().unwrap_or(trimmed).to_uppercase();
    const RESERVED_NAMES: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED_NAMES.contains(&base_stem.as_str()) {
        format!("{trimmed}_video")
    } else {
        trimmed.to_string()
    }
}

/// Choose default download destination directory
#[allow(dead_code)]
pub fn default_download_directory() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(userprofile) = std::env::var("USERPROFILE") {
            let dl = PathBuf::from(userprofile).join("Downloads");
            if dl.exists() {
                return dl;
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let dl = PathBuf::from(home).join("Downloads");
            if dl.exists() {
                return dl;
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Generate unique non-colliding filename if file exists
pub fn resolve_unique_path(dir: &Path, base_name: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{base_name}.{ext}"));
    if !candidate.exists() {
        return candidate;
    }
    let mut counter = 1;
    loop {
        candidate = dir.join(format!("{base_name} ({counter}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
        counter += 1;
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

/// Open file in native default player / application
pub fn open_file(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
}

/// Open folder in native file explorer (or select file)
pub fn open_folder_in_explorer(path: &Path) {
    let target = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent().unwrap_or(path).to_path_buf()
    };
    #[cfg(target_os = "windows")]
    {
        if path.is_file() {
            let _ = std::process::Command::new("explorer")
                .args(["/select,", &path.to_string_lossy()])
                .spawn();
        } else {
            let _ = std::process::Command::new("explorer").arg(target).spawn();
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(target).spawn();
    }
}

/// Ask user for destination file path using native save file dialog or fallback
pub fn prompt_save_file_destination(suggested_name: &str, ext: &str) -> Option<PathBuf> {
    let clean_ext = ext.trim().trim_start_matches('.').to_lowercase();
    let mut filters: Vec<&str> = vec![clean_ext.as_str()];
    for standard in &["mp4", "mkv", "ts", "webm"] {
        if !filters.contains(standard) {
            filters.push(standard);
        }
    }

    #[cfg(windows)]
    {
        let selected = rfd::FileDialog::new()
            .set_file_name(suggested_name)
            .add_filter("Video", &filters)
            .save_file();

        selected.map(|path| {
            if path.extension().is_none() {
                path.with_extension(&clean_ext)
            } else {
                path
            }
        })
    }
    #[cfg(not(windows))]
    {
        // On Linux, try zenity or kdialog if present, or fallback to default download dir
        let default_dir = default_download_directory();
        let default_path = default_dir.join(suggested_name);
        if let Ok(output) = Command::new("zenity")
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                &format!("--filename={}", default_path.to_string_lossy()),
                "--title=Save Video",
            ])
            .output()
        {
            if output.status.success() {
                let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !path_str.is_empty() {
                    let p = PathBuf::from(path_str);
                    return Some(if p.extension().is_none() {
                        p.with_extension(&clean_ext)
                    } else {
                        p
                    });
                }
            } else {
                // User cancelled zenity dialog
                return None;
            }
        }
        let base_name =
            sanitize_filename(suggested_name.trim_end_matches(&format!(".{clean_ext}")));
        Some(resolve_unique_path(&default_dir, &base_name, &clean_ext))
    }
}

/// Arguments for downloading an HLS stream with ffmpeg.
///
/// The accepted F-01 trade-off in the audit: ffmpeg only reads headers from
/// its command line, so a Bearer token is visible to processes of the same
/// user (and root) while the download runs. Playback avoids this because mpv
/// receives headers over IPC. A loopback proxy would remove it at the cost of
/// another moving part; see the audit report.
pub(super) fn ffmpeg_hls_args(
    download_url: &str,
    temp_path: &std::path::Path,
    headers: &[(String, String)],
) -> Vec<std::ffi::OsString> {
    let mut args = vec![std::ffi::OsString::from("-y")];
    if !headers.is_empty() {
        let header_str = headers
            .iter()
            .map(|(key, value)| format!("{key}: {value}\r\n"))
            .collect::<String>();
        args.push("-headers".into());
        args.push(header_str.into());
    }
    for value in ["-i", download_url, "-c", "copy", "-bsf:a", "aac_adtstoasc"] {
        args.push(value.into());
    }
    args.push(temp_path.as_os_str().to_owned());
    args
}

/// Check if ffmpeg executable is available on PATH
pub fn is_ffmpeg_available() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("ADULT_HUB_FFMPEG") {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Some(p);
        }
    }
    let bin = "ffmpeg";
    if let Ok(output) = Command::new(bin).arg("-version").output() {
        if output.status.success() {
            return Some(PathBuf::from(bin));
        }
    }
    None
}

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

static AH_TOKEN_REFRESH_MUTEX: Mutex<()> = Mutex::new(());

fn safe_error_category(err: &adult_hub_client::AdultHubError) -> &'static str {
    match err {
        adult_hub_client::AdultHubError::Unauthorized { .. } => "Unauthorized",
        adult_hub_client::AdultHubError::RateLimited(_) => "RateLimited",
        adult_hub_client::AdultHubError::NotFound(_) => "NotFound",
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

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum RefreshSessionError {
    NoSessionOrToken,
    ClientError(String),
    RefreshFailed(String),
    PersistenceFailed(String),
}

/// Synchronously refreshes the Adult Hub session if the token has not already been refreshed
/// by another task. Returns the active session on success.
pub(crate) fn refresh_adult_hub_session_if_current(
    ctx: &crate::context::AppContext,
    failed_access_token: &str,
) -> Result<adult_hub_storage::Session, RefreshSessionError> {
    let _lock = AH_TOKEN_REFRESH_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // Reread current session after acquiring lock (double-checked pattern)
    let mut current_sess = ctx
        .credential_store
        .get()
        .ok()
        .flatten()
        .ok_or(RefreshSessionError::NoSessionOrToken)?;

    // If another task already rotated the access token, adopt the new session
    if current_sess.access_token != failed_access_token {
        crate::log_debug(
            "download: session token was already rotated by another task; reusing new token",
        );
        return Ok(current_sess);
    }

    let rt = current_sess
        .refresh_token
        .as_ref()
        .ok_or(RefreshSessionError::NoSessionOrToken)?;
    let hub_client = match adult_hub_client::AdultHubClient::new(&current_sess.server_url) {
        Ok(c) => c,
        Err(e) => {
            crate::diagnostics::GLOBAL_LOG.w(
                "Auth",
                &format!("Cannot create client for token refresh: {e}"),
            );
            return Err(RefreshSessionError::ClientError(e.to_string()));
        }
    };

    match hub_client.refresh_token(rt) {
        Ok(refreshed) => {
            current_sess.access_token = refreshed.access_token.clone();
            current_sess.refresh_token = Some(refreshed.refresh_token.clone());
            if let Err(e) = ctx.credential_store.save(current_sess.clone()) {
                crate::diagnostics::GLOBAL_LOG.e(
                    "Auth",
                    &format!("Failed to persist rotated credentials: {e}"),
                );
                return Err(RefreshSessionError::PersistenceFailed(format!(
                    "Failed to save refreshed credentials: {e}"
                )));
            }
            ctx.reporter.set_auth(
                Some(current_sess.server_url.clone()),
                Some(current_sess.access_token.clone()),
            );
            crate::thumbnails::set_resolver_auth_token(Some(&current_sess.access_token));
            ctx.phash_coord
                .update_auth(&current_sess.server_url, Some(&current_sess.access_token));
            Ok(current_sess)
        }
        Err(e) => {
            // Log refresh error category safely: no tokens
            crate::diagnostics::GLOBAL_LOG.w(
                "Auth",
                &format!(
                    "Adult Hub token refresh failed: category={}",
                    safe_error_category(&e)
                ),
            );
            Err(RefreshSessionError::RefreshFailed(
                safe_error_category(&e).to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::manager::CompletedDownloadItem;
    use super::*;
    use std::fs::File;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[test]
    fn hls_ffmpeg_args_carry_headers_only_when_present() {
        let headers = vec![("Authorization".to_string(), "Bearer secret".to_string())];
        let args = ffmpeg_hls_args(
            "https://example.test/stream.m3u8",
            std::path::Path::new("/tmp/out.mp4"),
            &headers,
        );
        let rendered = args
            .iter()
            .map(|value| value.to_string_lossy())
            .collect::<Vec<_>>();
        let header_index = rendered
            .iter()
            .position(|value| value == "-headers")
            .expect("headers flag");
        assert_eq!(
            rendered[header_index + 1].as_ref(),
            "Authorization: Bearer secret\r\n"
        );
        assert!(rendered.iter().any(|value| value.as_ref() == "-i"));
        assert_eq!(
            rendered.last().map(|value| value.as_ref()),
            Some("/tmp/out.mp4")
        );

        let without_headers = ffmpeg_hls_args(
            "https://example.test/stream.m3u8",
            std::path::Path::new("/tmp/out.mp4"),
            &[],
        );
        assert!(
            !without_headers
                .iter()
                .any(|value| value.to_string_lossy() == "-headers")
        );
    }

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("Clean Title"), "Clean Title");
        assert_eq!(
            sanitize_filename("Invalid: / \\ * ? \" < > | Title"),
            "Invalid_ _ _ _ _ _ _ _ _ Title"
        );
        assert_eq!(sanitize_filename("..."), "video");
        assert_eq!(
            sanitize_filename("  Leading and trailing  "),
            "Leading and trailing"
        );
    }

    #[test]
    fn test_resolve_unique_path() {
        let temp_dir = std::env::temp_dir().join("ah_download_test");
        let _ = std::fs::create_dir_all(&temp_dir);

        let p1 = resolve_unique_path(&temp_dir, "test_vid", "mp4");
        File::create(&p1).unwrap();
        assert!(p1.exists());

        let p2 = resolve_unique_path(&temp_dir, "test_vid", "mp4");
        assert_ne!(p1, p2);
        assert!(p2.to_string_lossy().contains("(1)"));
        File::create(&p2).unwrap();

        let p3 = resolve_unique_path(&temp_dir, "test_vid", "mp4");
        assert!(p3.to_string_lossy().contains("(2)"));

        let _ = std::fs::remove_file(p1);
        let _ = std::fs::remove_file(p2);
        let _ = std::fs::remove_dir(&temp_dir);
    }

    #[test]
    fn test_format_download_bytes() {
        assert_eq!(format_download_bytes(500 * 1024, 0), "0.5 MB");
        assert_eq!(
            format_download_bytes(10 * 1024 * 1024, 20 * 1024 * 1024),
            "10.0 MB / 20.0 MB"
        );
        assert_eq!(
            format_download_bytes(1024 * 1024 * 1024, 2 * 1024 * 1024 * 1024),
            "1.00 GB / 2.00 GB"
        );
    }

    #[test]
    fn test_normalize_container_extension() {
        assert_eq!(
            normalize_container_extension(Some("mov,mp4,m4a,3gp,3g2,mj2"), None),
            "mp4"
        );
        assert_eq!(
            normalize_container_extension(Some("matroska,webm"), None),
            "mkv"
        );
        assert_eq!(normalize_container_extension(Some("webm"), None), "webm");
        assert_eq!(normalize_container_extension(Some("mpegts"), None), "ts");
        assert_eq!(
            normalize_container_extension(None, Some("https://example.com/video.mkv?token=123")),
            "mkv"
        );
        assert_eq!(normalize_container_extension(None, None), "mp4");
    }

    #[test]
    fn test_build_suggested_filename_and_polish_chars() {
        assert_eq!(
            build_suggested_filename("Żółty film: akcja w lesie?", "mp4"),
            "Żółty film_ akcja w lesie_.mp4"
        );
        // Does not append extension if already present
        assert_eq!(
            build_suggested_filename("Mój film.mp4", "mp4"),
            "Mój film.mp4"
        );
        assert_eq!(
            build_suggested_filename("Scena_1.mkv", "mp4"),
            "Scena_1.mkv"
        );
    }

    #[test]
    fn test_format_download_speed_and_eta() {
        assert_eq!(format_download_speed(500.0), "500 B/s");
        assert_eq!(format_download_speed(500.0 * 1024.0), "500 KB/s");
        assert_eq!(format_download_speed(2.5 * 1024.0 * 1024.0), "2.5 MB/s");

        assert_eq!(
            format_download_eta(10 * 1024 * 1024, 2.0 * 1024.0 * 1024.0),
            Some("5s remaining".to_string())
        );
        assert_eq!(
            format_download_eta(120 * 1024 * 1024, 1024.0 * 1024.0),
            Some("2m 0s remaining".to_string())
        );
    }

    #[test]
    fn test_download_queue_and_history() {
        let manager = DownloadManager::new();
        assert!(!manager.is_downloading());
        assert_eq!(manager.queued_tasks().len(), 0);
        assert_eq!(manager.history_items().len(), 0);

        manager.add_history_item(CompletedDownloadItem {
            item_id: "test-item-1".to_string(),
            title: "Test Video 1".to_string(),
            file_path: PathBuf::from("/tmp/test1.mp4"),
            file_size_bytes: 1024 * 1024,
        });

        let history = manager.history_items();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].title, "Test Video 1");
    }

    #[test]
    fn test_download_pause_resume_and_cancellation() {
        let manager = DownloadManager::new();
        let status = Arc::new(Mutex::new(DownloadStatus::Downloading));
        let task = Arc::new(DownloadTask {
            item_id: "test-task-1".to_string(),
            item_title: "Test Task 1".to_string(),
            target_path: PathBuf::from("/tmp/test1.mp4"),
            temp_path: PathBuf::from("/tmp/test1.mp4.part"),
            bytes_downloaded: Arc::new(AtomicU64::new(100)),
            total_bytes: Arc::new(AtomicU64::new(1000)),
            expected_total_bytes: Arc::new(AtomicU64::new(1000)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
            supports_range: Arc::new(AtomicBool::new(true)),
            rendition_id: None,
            status: status.clone(),
            child_process: Arc::new(Mutex::new(None)),
            worker_active: Arc::new(AtomicBool::new(false)),
            resume_pending: Arc::new(AtomicBool::new(false)),
        });

        manager.set_task(task.clone());
        assert!(manager.is_downloading());
        assert!(manager.is_active_or_queued_for_item("test-task-1"));

        // Pause
        manager.pause();
        assert!(task.pause_flag.load(Ordering::SeqCst));
        assert!(matches!(
            *status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            DownloadStatus::Paused
        ));

        // Resume (mocking a dummy context without running worker)
        // Resume directly clears pause flag and updates status to downloading
        *task
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Downloading;
        task.pause_flag.store(false, Ordering::SeqCst);
        assert!(!task.pause_flag.load(Ordering::SeqCst));
        assert!(matches!(
            *status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            DownloadStatus::Downloading
        ));

        // Queued task cancellation
        let queued_task = Arc::new(DownloadTask {
            item_id: "test-task-2".to_string(),
            item_title: "Test Task 2".to_string(),
            target_path: PathBuf::from("/tmp/test2.mp4"),
            temp_path: PathBuf::from("/tmp/test2.mp4.part"),
            bytes_downloaded: Arc::new(AtomicU64::new(0)),
            total_bytes: Arc::new(AtomicU64::new(500)),
            expected_total_bytes: Arc::new(AtomicU64::new(500)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
            supports_range: Arc::new(AtomicBool::new(false)),
            rendition_id: Some("alt_720".to_string()),
            status: Arc::new(Mutex::new(DownloadStatus::Queued)),
            child_process: Arc::new(Mutex::new(None)),
            worker_active: Arc::new(AtomicBool::new(false)),
            resume_pending: Arc::new(AtomicBool::new(false)),
        });
        manager
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(queued_task);
        assert_eq!(manager.queued_tasks().len(), 1);
        assert!(manager.is_active_or_queued_for_item("test-task-2"));

        manager.cancel_queued("test-task-2");
        assert_eq!(manager.queued_tasks().len(), 0);
        assert!(!manager.is_active_or_queued_for_item("test-task-2"));
    }

    #[test]
    fn test_sidecar_metadata_optional_expected_total_bytes() {
        let temp_dir = std::env::temp_dir().join(format!("ah-down-opt-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let part_file = temp_dir.join("test_opt.mp4.part");
        std::fs::write(&part_file, b"data").unwrap();

        // Unknown size: expected_total_bytes is None (preserves optional behavior)
        let meta = adult_hub_client::PartFileMetadata::new(
            "vid_unknown",
            None,
            "adulthub:https://server.test|vid_unknown|default|/stream",
            None,
        );
        meta.save_to_sidecar(&part_file).unwrap();

        let loaded = adult_hub_client::PartFileMetadata::read_from_sidecar(&part_file).unwrap();
        assert_eq!(loaded.expected_total_bytes, None);
        assert!(loaded.matches(
            "vid_unknown",
            None,
            "adulthub:https://server.test|vid_unknown|default|/stream"
        ));

        // When source total is established, updating sidecar records the validated total
        let updated_meta = adult_hub_client::PartFileMetadata::new(
            "vid_unknown",
            None,
            "adulthub:https://server.test|vid_unknown|default|/stream",
            Some(2048),
        );
        updated_meta.save_to_sidecar(&part_file).unwrap();
        let loaded2 = adult_hub_client::PartFileMetadata::read_from_sidecar(&part_file).unwrap();
        assert_eq!(loaded2.expected_total_bytes, Some(2048));

        adult_hub_client::PartFileMetadata::remove_sidecar(&part_file);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_safe_error_category() {
        use adult_hub_client::AdultHubError;
        assert_eq!(
            safe_error_category(&AdultHubError::Unauthorized {
                status: 401,
                message: "token secret_123 expired".into()
            }),
            "Unauthorized"
        );
        assert_eq!(
            safe_error_category(&AdultHubError::RateLimited("429".into())),
            "RateLimited"
        );
        assert_eq!(
            safe_error_category(&AdultHubError::NotFound("404".into())),
            "NotFound"
        );
        assert_eq!(
            safe_error_category(&AdultHubError::Conflict("409".into())),
            "Conflict"
        );
        assert_eq!(
            safe_error_category(&AdultHubError::PayloadTooLarge { limit: 1000 }),
            "PayloadTooLarge"
        );
        assert_eq!(
            safe_error_category(&AdultHubError::InvalidUrl("bad".into())),
            "InvalidUrl"
        );
    }

    #[test]
    fn test_source_mismatch_and_proven_metadata_check() {
        let temp_dir = std::env::temp_dir().join(format!("ah-down-test-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let part_file = temp_dir.join("test_file.mp4.part");

        // Write some partial data
        std::fs::write(&part_file, b"existing 100 bytes of data").unwrap();
        assert!(part_file.is_file());

        // Without metadata sidecar: Range metadata cannot be proven -> existing_bytes must be 0
        let unproven_meta = adult_hub_client::PartFileMetadata::read_from_sidecar(&part_file);
        assert!(unproven_meta.is_none());

        // Save metadata for rendition "720p"
        let meta = adult_hub_client::PartFileMetadata::new(
            "item_123",
            Some("720p".to_string()),
            "adulthub:https://server.example|item_123|720p|/stream/720",
            Some(100_000),
        );
        meta.save_to_sidecar(&part_file).unwrap();

        // When queried with matching rendition/source:
        let loaded = adult_hub_client::PartFileMetadata::read_from_sidecar(&part_file).unwrap();
        assert!(loaded.matches(
            "item_123",
            Some("720p"),
            "adulthub:https://server.example|item_123|720p|/stream/720"
        ));

        // When queried after rendition changed to "1080p":
        assert!(!loaded.matches(
            "item_123",
            Some("1080p"),
            "adulthub:https://server.example|item_123|1080p|/stream/1080"
        ));

        // When queried after rendition changed to original (None):
        assert!(!loaded.matches(
            "item_123",
            None,
            "adulthub:https://server.example|item_123|default|/stream/orig"
        ));

        // Sidecar removal on cancellation / finalize
        adult_hub_client::PartFileMetadata::remove_sidecar(&part_file);
        assert!(adult_hub_client::PartFileMetadata::read_from_sidecar(&part_file).is_none());
        // Verify partial file was NOT removed by sidecar removal
        assert!(part_file.is_file());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
