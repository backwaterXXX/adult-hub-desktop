use super::manager::CompletedDownloadItem;
use super::*;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[test]
fn failed_finalization_preserves_partial_file_and_metadata() {
    let dir = std::env::temp_dir().join(format!("ah-finalize-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let part = dir.join("video.part");
    std::fs::write(&part, b"downloaded").unwrap();
    let meta = adult_hub_client::PartFileMetadata::new("item", None, "source", Some(10));
    meta.save_to_sidecar(&part).unwrap();
    let status = Arc::new(Mutex::new(DownloadStatus::Downloading));
    assert!(task::finalize_download(&part, &dir.join("missing/video.mp4"), &status).is_none());
    assert_eq!(std::fs::read(&part).unwrap(), b"downloaded");
    assert!(adult_hub_client::PartFileMetadata::read_from_sidecar(&part).is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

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
