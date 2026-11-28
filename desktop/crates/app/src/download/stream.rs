//! Stream negotiation and the transfer helpers: container normalisation, source
//! resolution, range/resume negotiation and the ffmpeg HLS path.
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::manager::{CompletedDownloadItem, DownloadManager};
use super::task::{DownloadStatus, DownloadTask, finalize_download};
use super::{
    RefreshSessionError, ffmpeg_hls_args, is_ffmpeg_available, refresh_adult_hub_session_if_current,
};

/// Normalize container string or stream URL into a single valid file extension.
/// Ensures that multi-format aliases like "mov,mp4,m4a,3gp,3g2,mj2" or "matroska,webm"
/// are mapped to a single real extension ("mp4", "mkv", "webm", "ts", etc.).
pub fn normalize_container_extension(container: Option<&str>, url: Option<&str>) -> &'static str {
    if let Some(c) = container {
        let trimmed = c.trim().to_lowercase();
        if !trimmed.is_empty() {
            // Check for multi-format or specific containers
            if trimmed.contains("mp4") || trimmed.contains("m4v") {
                return "mp4";
            }
            if trimmed.contains("matroska") || trimmed.contains("mkv") {
                return "mkv";
            }
            if trimmed.contains("webm") {
                return "webm";
            }
            if trimmed.contains("mpegts") || trimmed.contains("ts") {
                return "ts";
            }
            if trimmed.contains("mov") {
                return "mov";
            }
            if trimmed.contains("avi") {
                return "avi";
            }
            if trimmed.contains("flv") {
                return "flv";
            }
            if trimmed.contains("wmv") {
                return "wmv";
            }
            if trimmed.contains("mp3") {
                return "mp3";
            }
            let single = trimmed.trim_start_matches('.').trim();
            if !single.contains(',')
                && !single.contains(' ')
                && single.len() <= 5
                && single.chars().all(|ch| ch.is_ascii_alphanumeric())
            {
                match single {
                    "mp4" | "m4v" => return "mp4",
                    "mkv" => return "mkv",
                    "webm" => return "webm",
                    "ts" => return "ts",
                    "mov" => return "mov",
                    "avi" => return "avi",
                    "flv" => return "flv",
                    "wmv" => return "wmv",
                    _ => {}
                }
            }
        }
    }

    if let Some(u) = url {
        let clean_url = u.split('?').next().unwrap_or(u);
        let path = clean_url.trim_end_matches('/');
        if let Some(ext) = path.rsplit('.').next() {
            let lower = ext.to_lowercase();
            match lower.as_str() {
                "mp4" | "m4v" => return "mp4",
                "mkv" => return "mkv",
                "webm" => return "webm",
                "ts" => return "ts",
                "mov" => return "mov",
                "avi" => return "avi",
                "flv" => return "flv",
                "wmv" => return "wmv",
                _ => {}
            }
        }
    }

    "mp4"
}

/// Streams an HLS playlist through ffmpeg with cancel/pause handling.
/// Returns `true` when the task was completed or stopped here, `false` when
/// the caller must fall back to the plain HTTP path.
pub(super) fn download_hls_stream(
    ctx: &crate::context::AppContext,
    task: &DownloadTask,
    manager: &DownloadManager,
    url: &str,
    headers: &[(String, String)],
) -> bool {
    if let Some(ffmpeg_bin) = is_ffmpeg_available() {
        let mut cmd = Command::new(&ffmpeg_bin);
        cmd.args(ffmpeg_hls_args(url, &task.temp_path, headers));
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());

        match cmd.spawn() {
            Ok(child) => {
                *task
                    .child_process
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child);
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    if task.cancel_flag.load(Ordering::SeqCst) {
                        if let Ok(mut ch) = task.child_process.lock() {
                            if let Some(mut c) = ch.take() {
                                let _ = c.kill();
                                let _ = c.wait();
                            }
                        }
                        let _ = std::fs::remove_file(&task.temp_path);
                        *task
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            DownloadStatus::Error("Download cancelled".into());
                        manager.advance_queue_if_idle(ctx);
                        return true;
                    }
                    if task.pause_flag.load(Ordering::SeqCst) {
                        if let Ok(mut ch) = task.child_process.lock() {
                            if let Some(mut c) = ch.take() {
                                let _ = c.kill();
                                let _ = c.wait();
                            }
                        }
                        *task
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            DownloadStatus::Paused;
                        return true;
                    }
                    if let Ok(meta) = task.temp_path.metadata() {
                        task.bytes_downloaded.store(meta.len(), Ordering::SeqCst);
                    }
                    if let Ok(mut ch) = task.child_process.lock() {
                        if let Some(ref mut c) = *ch {
                            if let Ok(Some(exit)) = c.try_wait() {
                                if exit.success() {
                                    break;
                                } else {
                                    let _ = std::fs::remove_file(&task.temp_path);
                                    *task
                                        .status
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                        DownloadStatus::Error("Transcoding stream failed".into());
                                    manager.advance_queue_if_idle(ctx);
                                    return true;
                                }
                            }
                        }
                    }
                }
                if let Some(final_dest) =
                    finalize_download(&task.temp_path, &task.target_path, &task.status)
                {
                    let size = task.bytes_downloaded.load(Ordering::SeqCst);
                    manager.add_history_item(CompletedDownloadItem {
                        item_id: task.item_id.clone(),
                        title: task.item_title.clone(),
                        file_path: final_dest,
                        file_size_bytes: size,
                    });
                }
                manager.advance_queue_if_idle(ctx);
                return true;
            }
            Err(e) => {
                crate::diagnostics::GLOBAL_LOG
                    .w("Download", &format!("Could not spawn ffmpeg: {e}"));
            }
        }
    }
    false
}

/// Where a queued download actually reads from, plus the identity that lets a
/// partial file be matched to its source.
pub(super) struct ResolvedDownloadSource {
    pub(super) url: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) is_local_file: bool,
    pub(super) identity: String,
}

/// Resolves the media URL and headers for a queued task, refreshing the token
/// once when the descriptor endpoint answers 401. The error is the message the
/// task should surface.
pub(super) fn resolve_download_source(
    ctx: &crate::context::AppContext,
    task: &DownloadTask,
) -> Result<ResolvedDownloadSource, String> {
    let session = ctx.credential_store.get().ok().flatten();
    let download_url;
    let mut download_headers = Vec::new();
    let mut is_local_file = false;
    let source_identity;

    if task.item_id == "sample" || task.item_id == "sample2" {
        let filename = if task.item_id == "sample2" {
            "sample2.mp4"
        } else {
            "sample.mp4"
        };
        download_url = crate::options::resolve_named_sample_media(filename);
        if !download_url.starts_with("http://") && !download_url.starts_with("https://") {
            is_local_file = true;
        }
        source_identity = format!("sample:{filename}");
    } else if task.item_id.starts_with("direct:") {
        download_url = task
            .item_id
            .strip_prefix("direct:")
            .unwrap_or(&task.item_id)
            .to_owned();
        is_local_file = true;
        source_identity = format!("direct:{download_url}");
    } else {
        let Some(mut active_session) = session.clone() else {
            return Err("Sign in to Adult Hub before downloading this video.".into());
        };

        let client = match adult_hub_client::AdultHubClient::new(&active_session.server_url) {
            Ok(c) => c.with_token(&active_session.access_token),
            Err(e) => {
                return Err(format!("Invalid Adult Hub server configuration: {e}"));
            }
        };

        // Fetch playback descriptor, refreshing token if 401
        let mut descriptor_res = client.get_playback_descriptor(&task.item_id);
        if let Err(ref err) = descriptor_res {
            if err.is_unauthorized() {
                match refresh_adult_hub_session_if_current(ctx, &active_session.access_token) {
                    Ok(new_sess) => {
                        active_session = new_sess;
                        client.set_token(Some(active_session.access_token.clone()));
                        descriptor_res = client.get_playback_descriptor(&task.item_id);
                    }
                    Err(RefreshSessionError::PersistenceFailed(msg)) => {
                        return Err(format!(
                            "Failed to persist refreshed session ({msg}). Please sign in again."
                        ));
                    }
                    Err(_) => {}
                }
            }
        }

        let descriptor = match descriptor_res {
            Ok(d) => d,
            Err(err) => {
                let msg = if err.is_unauthorized() {
                    "Session expired (401 Unauthorized). Please sign in again.".to_string()
                } else {
                    format!(
                        "Could not resolve download descriptor: {}",
                        crate::playback::format_safe_adult_hub_error(&err)
                    )
                };
                return Err(msg);
            }
        };

        // Safely set expected_total_bytes and total_bytes from current descriptor / rendition
        let descriptor_file_size = if let Some(ref rid) = task.rendition_id {
            if rid != "original" {
                descriptor
                    .rendition_by_id(rid)
                    .and_then(|r| r.file_size_bytes)
                    .or(descriptor.file_size_bytes)
            } else {
                descriptor.file_size_bytes
            }
        } else {
            descriptor.file_size_bytes
        };

        if let Some(sz) = descriptor_file_size {
            if sz > 0 {
                task.expected_total_bytes.store(sz, Ordering::SeqCst);
                task.total_bytes.store(sz, Ordering::SeqCst);
            }
        }

        let stream_path = descriptor.rendition_stream_path(task.rendition_id.as_deref());
        let Some(stream_path) = stream_path else {
            return Err("No stream path available in Adult Hub playback descriptor".into());
        };

        let resolved = match client.resolve_stream_url(stream_path) {
            Ok(u) => u,
            Err(e) => {
                return Err(format!("Invalid stream URL: {e}"));
            }
        };

        // client.resolve_stream_url(stream_path) has already validated canonical origin
        // (including port canonicalization) and rejected embedded credentials.
        download_url = resolved;
        let token_val = client
            .token()
            .unwrap_or_else(|| active_session.access_token.clone());
        download_headers.push(("Authorization".to_string(), format!("Bearer {token_val}")));
        source_identity = format!(
            "adulthub:{}|{}|{}|{}",
            active_session.server_url.trim_end_matches('/'),
            task.item_id,
            task.rendition_id.as_deref().unwrap_or("default"),
            stream_path
        );
    }
    Ok(ResolvedDownloadSource {
        url: download_url,
        headers: download_headers,
        is_local_file,
        identity: source_identity,
    })
}

/// A stream response whose resume position has already been negotiated.
pub(super) struct NegotiatedStream {
    pub(super) response: reqwest::blocking::Response,
    pub(super) resume_from: u64,
    pub(super) total_bytes: Option<u64>,
    pub(super) accepts_ranges: bool,
    pub(super) content_type: String,
}

/// Opens the stream and settles which byte the body starts at, so the caller
/// writes from a known offset. The error is the message the task should surface.
pub(super) fn negotiate_stream(
    ctx: &crate::context::AppContext,
    task: &DownloadTask,
    download_url: &str,
    download_headers: &mut Vec<(String, String)>,
    mut resume_from: u64,
    download_started: Instant,
) -> Result<NegotiatedStream, String> {
    // A request that carries the account token may only follow redirects within
    // its own origin. reqwest does not strip custom credential headers on
    // cross-host redirects, so the default policy would leak the token.
    let redirect_policy = if download_headers.is_empty() {
        reqwest::redirect::Policy::default()
    } else {
        let origin = url::Url::parse(download_url)
            .ok()
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default();
        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("too many redirects")
            } else if attempt.url().origin().ascii_serialization() == origin {
                attempt.follow()
            } else {
                attempt.stop()
            }
        })
    };

    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .redirect(redirect_policy)
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let send_stream_request = |range_offset: u64,
                               hdrs: &[(String, String)]|
     -> reqwest::Result<reqwest::blocking::Response> {
        let mut req = client.get(download_url);
        for (k, v) in hdrs {
            req = req.header(k, v);
        }
        if range_offset > 0 {
            req = req.header("Range", format!("bytes={range_offset}-"));
        }
        req.send()
    };

    let mut response = match send_stream_request(resume_from, download_headers) {
        Ok(resp) => resp,
        Err(e) => {
            crate::log_debug(&format!("download: connection error: {e}"));
            return Err(format!("Connection error: {e}"));
        }
    };

    // If 401 in Adult Hub mode, attempt token renewal and retry once
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        let failed_token = download_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .and_then(|(_, v)| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            })
            .unwrap_or("");
        match refresh_adult_hub_session_if_current(ctx, failed_token) {
            Ok(new_sess) => {
                download_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                download_headers.push((
                    "Authorization".to_string(),
                    format!("Bearer {}", new_sess.access_token),
                ));
                if let Ok(retried) = send_stream_request(resume_from, download_headers) {
                    response = retried;
                }
            }
            Err(RefreshSessionError::PersistenceFailed(msg)) => {
                return Err(format!(
                    "Failed to persist refreshed session ({msg}). Please sign in again."
                ));
            }
            Err(_) => {}
        }
    }

    let prev_expected = {
        let e = task.expected_total_bytes.load(Ordering::SeqCst);
        if e > 0 {
            Some(e)
        } else {
            let t = task.total_bytes.load(Ordering::SeqCst);
            if t > 0 { Some(t) } else { None }
        }
    };

    let cr_hdr = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok());

    let mut outcome = adult_hub_client::evaluate_range_resume(
        response.status().as_u16(),
        cr_hdr,
        response.content_length(),
        resume_from,
        prev_expected,
    );

    // If 416 was returned when trying to resume with resume_from,
    // safely restart from byte 0:
    if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && resume_from > 0 {
        crate::log_debug("download: 416 Range Not Satisfiable; attempting restart from byte 0");
        match send_stream_request(0, download_headers) {
            Ok(retried) => {
                response = retried;
                let cr = response
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok());
                outcome = adult_hub_client::evaluate_range_resume(
                    response.status().as_u16(),
                    cr,
                    response.content_length(),
                    0,
                    prev_expected,
                );
            }
            Err(e) => {
                return Err(format!("Connection error on restart: {e}"));
            }
        }
    }

    // If range resume evaluation required a restart (e.g. 206 start offset mismatch or missing Content-Range),
    // and the response was NOT already an HTTP 200 full stream, request the full stream from byte 0:
    if let adult_hub_client::RangeResumeOutcome::Restart { ref reason, .. } = outcome {
        if response.status() != reqwest::StatusCode::OK {
            crate::log_debug(&format!(
                "download: range resume incompatible ({reason}); requesting full stream from byte 0"
            ));
            match send_stream_request(0, download_headers) {
                Ok(retried) => {
                    response = retried;
                    let cr = response
                        .headers()
                        .get("content-range")
                        .and_then(|v| v.to_str().ok());
                    outcome = adult_hub_client::evaluate_range_resume(
                        response.status().as_u16(),
                        cr,
                        response.content_length(),
                        0,
                        prev_expected,
                    );
                }
                Err(e) => {
                    return Err(format!("Connection error on full restart: {e}"));
                }
            }
        }
    }

    let current_source_total = match outcome {
        adult_hub_client::RangeResumeOutcome::Error { message, .. } => {
            return Err(message);
        }
        adult_hub_client::RangeResumeOutcome::Resume {
            start_byte,
            total_bytes,
        } => {
            if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                task.supports_range.store(true, Ordering::SeqCst);
            }
            if let Some(tot) = total_bytes {
                task.total_bytes.store(tot, Ordering::SeqCst);
                if task.expected_total_bytes.load(Ordering::SeqCst) == 0 {
                    task.expected_total_bytes.store(tot, Ordering::SeqCst);
                }
            }
            resume_from = start_byte;
            total_bytes
        }
        adult_hub_client::RangeResumeOutcome::Restart {
            reason,
            total_bytes,
        } => {
            crate::log_debug(&format!(
                "download: range resume incompatible ({reason}); restarting from byte 0"
            ));
            resume_from = 0;
            if let Some(tot) = total_bytes {
                task.total_bytes.store(tot, Ordering::SeqCst);
                task.expected_total_bytes.store(tot, Ordering::SeqCst);
            }
            total_bytes
        }
    };

    let is_partial = response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    crate::log_debug(&format!(
        "download: HTTP {} after {} ms, resume_from={resume_from} bytes, partial={is_partial}",
        response.status().as_u16(),
        download_started.elapsed().as_millis()
    ));

    let accepts_ranges = response
        .headers()
        .get("accept-ranges")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    Ok(NegotiatedStream {
        response,
        resume_from,
        total_bytes: current_source_total,
        accepts_ranges,
        content_type,
    })
}
