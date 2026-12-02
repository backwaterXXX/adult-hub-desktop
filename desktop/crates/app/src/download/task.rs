//! One download task: its status, the worker that runs it and the finalisation
//! steps that publish the finished file.
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::manager::{CompletedDownloadItem, DownloadManager};
use super::resolve_unique_path;
use super::stream::{
    NegotiatedStream, download_hls_stream, negotiate_stream, resolve_download_source,
};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DownloadStatus {
    Idle,
    Queued,
    Preparing,
    Downloading,
    Paused,
    Completed {
        folder_path: PathBuf,
        file_path: PathBuf,
    },
    Error(String),
}

pub struct DownloadTask {
    pub item_id: String,
    pub item_title: String,
    pub target_path: PathBuf,
    pub temp_path: PathBuf,
    pub bytes_downloaded: Arc<AtomicU64>,
    pub total_bytes: Arc<AtomicU64>,
    pub expected_total_bytes: Arc<AtomicU64>,
    pub cancel_flag: Arc<AtomicBool>,
    pub pause_flag: Arc<AtomicBool>,
    pub supports_range: Arc<AtomicBool>,
    pub rendition_id: Option<String>,
    pub status: Arc<Mutex<DownloadStatus>>,
    pub child_process: Arc<Mutex<Option<Child>>>,
    pub worker_active: Arc<AtomicBool>,
    pub resume_pending: Arc<AtomicBool>,
}

/// Execute a single download task (called sequentially from queue worker thread)
pub(super) fn run_download_task(
    ctx: &crate::context::AppContext,
    task: Arc<DownloadTask>,
    manager: DownloadManager,
) {
    struct WorkerGuard {
        task: Arc<DownloadTask>,
        manager: DownloadManager,
        ctx: crate::context::AppContext,
    }

    impl Drop for WorkerGuard {
        fn drop(&mut self) {
            self.task.worker_active.store(false, Ordering::SeqCst);
            if self.task.resume_pending.swap(false, Ordering::SeqCst)
                && !self.task.cancel_flag.load(Ordering::SeqCst)
                && !self.task.pause_flag.load(Ordering::SeqCst)
                && self
                    .task
                    .worker_active
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                let mgr = self.manager.clone();
                let task_clone = self.task.clone();
                let ctx_clone = self.ctx.clone();
                std::thread::spawn(move || {
                    run_download_task(&ctx_clone, task_clone, mgr);
                });
            }
        }
    }

    task.worker_active.store(true, Ordering::SeqCst);
    let _worker_guard = WorkerGuard {
        task: task.clone(),
        manager: manager.clone(),
        ctx: ctx.clone(),
    };

    let download_started = std::time::Instant::now();
    crate::log_debug("download: task picked up from queue");

    // Step 1: Ensure target parent directory exists
    if let Some(parent) = task.target_path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            crate::log_debug(&format!("download: cannot create target directory: {e}"));
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                DownloadStatus::Error(format!("Cannot create directory: {e}"));
            manager.advance_queue_if_idle(ctx);
            return;
        }
    }

    let source = match resolve_download_source(ctx, &task) {
        Ok(source) => source,
        Err(message) => {
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                DownloadStatus::Error(message);
            manager.advance_queue_if_idle(ctx);
            return;
        }
    };
    let download_url = source.url;
    let mut download_headers = source.headers;
    let is_local_file = source.is_local_file;
    let source_identity = source.identity;

    let mut existing_bytes = 0;
    if !is_local_file && task.temp_path.is_file() {
        if let Some(meta) = adult_hub_client::PartFileMetadata::read_from_sidecar(&task.temp_path) {
            if meta.matches(
                &task.item_id,
                task.rendition_id.as_deref(),
                &source_identity,
            ) {
                existing_bytes = task.temp_path.metadata().map(|m| m.len()).unwrap_or(0);
            } else {
                crate::log_debug(
                    "download: partial file source identity or rendition mismatch; resetting to byte 0",
                );
                existing_bytes = 0;
            }
        } else {
            crate::log_debug(
                "download: partial file exists but Range metadata cannot be proven; resetting to byte 0",
            );
            existing_bytes = 0;
        }
    }

    if task.cancel_flag.load(Ordering::SeqCst) {
        *task
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            DownloadStatus::Error("Download cancelled".into());
        let _ = std::fs::remove_file(&task.temp_path);
        adult_hub_client::PartFileMetadata::remove_sidecar(&task.temp_path);
        manager.advance_queue_if_idle(ctx);
        return;
    }

    // Step 3: Handle direct local media copy
    if is_local_file {
        copy_local_media(ctx, &task, &manager, &download_url);
        return;
    }

    // Step 4: Stream download via HTTP with Range support
    *task
        .status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Downloading;

    let negotiated = match negotiate_stream(
        ctx,
        &task,
        &download_url,
        &mut download_headers,
        existing_bytes,
        download_started,
        source.session.as_ref(),
    ) {
        Ok(negotiated) => negotiated,
        Err(message) => {
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                DownloadStatus::Error(message);
            manager.advance_queue_if_idle(ctx);
            return;
        }
    };
    let NegotiatedStream {
        mut response,
        resume_from,
        total_bytes: current_source_total,
        accepts_ranges,
        content_type,
    } = negotiated;
    existing_bytes = resume_from;

    if accepts_ranges {
        task.supports_range.store(true, Ordering::SeqCst);
    }

    let is_m3u8 = download_url.contains(".m3u8")
        || content_type.contains("application/vnd.apple.mpegurl")
        || content_type.contains("application/x-mpegurl");

    // Step 5: Segmented stream handling (HLS)
    if is_m3u8 && download_hls_stream(ctx, &task, &manager, &download_url, &download_headers) {
        return;
    }

    // Step 6: Direct stream download with Range append or fresh create
    let mut out_file =
        if existing_bytes > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            task.bytes_downloaded
                .store(existing_bytes, Ordering::SeqCst);
            let f = match std::fs::OpenOptions::new()
                .append(true)
                .open(&task.temp_path)
            {
                Ok(f) => f,
                Err(e) => {
                    *task
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        DownloadStatus::Error(format!("Cannot resume file: {e}"));
                    manager.advance_queue_if_idle(ctx);
                    return;
                }
            };
            let meta = adult_hub_client::PartFileMetadata::new(
                &task.item_id,
                task.rendition_id.clone(),
                &source_identity,
                current_source_total,
            );
            let _ = meta.save_to_sidecar(&task.temp_path);
            f
        } else if response.status() == reqwest::StatusCode::OK
            || response.status() == reqwest::StatusCode::PARTIAL_CONTENT
        {
            task.bytes_downloaded.store(0, Ordering::SeqCst);
            let f = match File::create(&task.temp_path) {
                Ok(f) => f,
                Err(e) => {
                    *task
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        DownloadStatus::Error(format!("Cannot write file: {e}"));
                    manager.advance_queue_if_idle(ctx);
                    return;
                }
            };
            let meta = adult_hub_client::PartFileMetadata::new(
                &task.item_id,
                task.rendition_id.clone(),
                &source_identity,
                current_source_total,
            );
            let _ = meta.save_to_sidecar(&task.temp_path);
            f
        } else {
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Error(
                format!("Server returned unexpected status {}", response.status()),
            );
            manager.advance_queue_if_idle(ctx);
            return;
        };

    let mut buffer = [0u8; 64 * 1024]; // 64 KB streaming buffer
    let mut downloaded_accum = task.bytes_downloaded.load(Ordering::SeqCst);

    loop {
        if task.cancel_flag.load(Ordering::SeqCst) {
            drop(out_file);
            let _ = std::fs::remove_file(&task.temp_path);
            adult_hub_client::PartFileMetadata::remove_sidecar(&task.temp_path);
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                DownloadStatus::Error("Download cancelled".into());
            manager.advance_queue_if_idle(ctx);
            return;
        }

        if task.pause_flag.load(Ordering::SeqCst) {
            let _ = out_file.flush();
            drop(out_file);
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Paused;
            return;
        }

        match response.read(&mut buffer) {
            Ok(0) => break, // EOF
            Ok(n) => {
                if let Err(e) = out_file.write_all(&buffer[..n]) {
                    crate::log_debug(&format!(
                        "download: write error after {downloaded_accum} bytes: {e}"
                    ));
                    drop(out_file);
                    *task
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        DownloadStatus::Error(format!("Write error (disk full?): {e}"));
                    manager.advance_queue_if_idle(ctx);
                    return;
                }
                downloaded_accum += n as u64;
                task.bytes_downloaded
                    .store(downloaded_accum, Ordering::SeqCst);
            }
            Err(e) => {
                crate::log_debug(&format!(
                    "download: network read error after {downloaded_accum} bytes: {e}"
                ));
                let _ = out_file.flush();
                drop(out_file);
                // Do NOT delete task.temp_path on network read error: preserve partial data for future resume!
                *task
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    DownloadStatus::Error(format!("Network read error: {e}"));
                manager.advance_queue_if_idle(ctx);
                return;
            }
        }
    }

    if let Err(e) = out_file.flush() {
        drop(out_file);
        *task
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            DownloadStatus::Error(format!("Flush error: {e}"));
        manager.advance_queue_if_idle(ctx);
        return;
    }
    drop(out_file);

    if let Some(total) = current_source_total {
        if downloaded_accum != total {
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Error(
                format!("Incomplete download: {downloaded_accum} of {total} bytes"),
            );
            manager.advance_queue_if_idle(ctx);
            return;
        }
    }
    finish_download(ctx, &task, &manager, download_started);
}

/// Copies a bundled or direct local file into place, so the task never reaches
/// the HTTP path.
fn copy_local_media(
    ctx: &crate::context::AppContext,
    task: &DownloadTask,
    manager: &DownloadManager,
    download_url: &str,
) {
    *task
        .status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Downloading;
    let src_path = Path::new(download_url);
    if !src_path.is_file() {
        *task
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            DownloadStatus::Error(format!("Local source file not found: {}", download_url));
        manager.advance_queue_if_idle(ctx);
        return;
    }
    if let Ok(meta) = src_path.metadata() {
        task.total_bytes.store(meta.len(), Ordering::SeqCst);
    }
    if let Err(e) = std::fs::copy(src_path, &task.temp_path) {
        *task
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            DownloadStatus::Error(format!("Copy error: {e}"));
        let _ = std::fs::remove_file(&task.temp_path);
        manager.advance_queue_if_idle(ctx);
        return;
    }
    let final_bytes = task.total_bytes.load(Ordering::SeqCst);
    task.bytes_downloaded.store(final_bytes, Ordering::SeqCst);
    if let Some(final_dest) = finalize_download(&task.temp_path, &task.target_path, &task.status) {
        manager.add_history_item(CompletedDownloadItem {
            item_id: task.item_id.clone(),
            title: task.item_title.clone(),
            file_path: final_dest,
            file_size_bytes: final_bytes,
        });
    }
    manager.advance_queue_if_idle(ctx);
}

/// Publishes the finished file and frees the queue slot. Only runs once the
/// bytes are on disk, so it has no path that aborts the task.
fn finish_download(
    ctx: &crate::context::AppContext,
    task: &DownloadTask,
    manager: &DownloadManager,
    download_started: Instant,
) {
    if let Some(final_dest) = finalize_download(&task.temp_path, &task.target_path, &task.status) {
        let size = task.bytes_downloaded.load(Ordering::SeqCst);
        crate::log_debug(&format!(
            "download: completed {size} bytes in {} s",
            download_started.elapsed().as_secs()
        ));
        manager.add_history_item(CompletedDownloadItem {
            item_id: task.item_id.clone(),
            title: task.item_title.clone(),
            file_path: final_dest,
            file_size_bytes: size,
        });
    }
    manager.advance_queue_if_idle(ctx);
}

/// Atomically move temp .part file to final destination and avoid silent overwrites
pub(super) fn finalize_download(
    temp_path: &Path,
    target_path: &Path,
    status: &Arc<Mutex<DownloadStatus>>,
) -> Option<PathBuf> {
    let final_dest = if target_path.exists() {
        let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
        let stem = target_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("video");
        let ext = target_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mp4");
        resolve_unique_path(parent, stem, ext)
    } else {
        target_path.to_path_buf()
    };

    if let Err(e) = std::fs::rename(temp_path, &final_dest) {
        // Fallback to copy + remove if across filesystem boundary
        let copied = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&final_dest)
            .and_then(|mut destination| {
                let result = File::open(temp_path)
                    .and_then(|mut source| std::io::copy(&mut source, &mut destination));
                if result.is_err() {
                    drop(destination);
                    let _ = std::fs::remove_file(&final_dest);
                }
                result
            });
        if let Err(ce) = copied {
            *status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                DownloadStatus::Error(format!("Failed to save final file: {ce} (rename err: {e})"));
            return None;
        }
        let _ = std::fs::remove_file(temp_path);
    }
    adult_hub_client::PartFileMetadata::remove_sidecar(temp_path);

    let folder = final_dest
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    *status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Completed {
        folder_path: folder,
        file_path: final_dest.clone(),
    };
    Some(final_dest)
}
