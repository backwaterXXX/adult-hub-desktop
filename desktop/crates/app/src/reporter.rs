use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// A queued report leaves at most this long after the last one.
const PROGRESS_COALESCE_DELAY: Duration = Duration::from_millis(500);

/// A pause checkpoint is sent immediately, but repeated pause clicks within
/// this window share one PUT instead of flooding the server.
const CHECKPOINT_MIN_INTERVAL: Duration = Duration::from_secs(1);

/// Server progress below this position is noise, except for a play-through that
/// ended early (a clip shorter than the threshold) — those arrive as `is_played`.
const MIN_REPORTED_POSITION_MS: u64 = 5000;

/// How long logout waits for the final progress write before it goes ahead
/// anyway. A failing or hanging write must never block signing out.
pub const FINAL_PROGRESS_TIMEOUT: Duration = Duration::from_secs(2);

/// Writes the reporter knows how to make. Behind a trait so the queueing, the
/// logout deadline and the quality report can be tested without a server.
pub trait ProgressTransport: Send + Sync {
    fn put_watch_progress(
        &self,
        server_url: &str,
        access_token: &str,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
        is_played: bool,
    ) -> Result<(), String>;

    fn post_playback_quality(
        &self,
        server_url: &str,
        access_token: &str,
        report: &adult_hub_client::PlaybackQualityReport,
    ) -> Result<(), String>;
}

/// The production transport: the ordinary Adult Hub client.
pub struct HttpProgressTransport;

impl ProgressTransport for HttpProgressTransport {
    fn put_watch_progress(
        &self,
        server_url: &str,
        access_token: &str,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
        is_played: bool,
    ) -> Result<(), String> {
        let client =
            adult_hub_client::AdultHubClient::new(server_url).map_err(|e| e.to_string())?;
        let authed = client.with_token(access_token.to_string());
        let request = adult_hub_client::WatchProgressUpsertRequest {
            position_seconds: position_ms / 1000,
            duration_seconds: duration_ms / 1000,
            is_played,
            played_percentage: None,
            last_watched_at: None,
        };
        authed
            .put_watch_progress(video_id, &request)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn post_playback_quality(
        &self,
        server_url: &str,
        access_token: &str,
        report: &adult_hub_client::PlaybackQualityReport,
    ) -> Result<(), String> {
        let client =
            adult_hub_client::AdultHubClient::new(server_url).map_err(|e| e.to_string())?;
        client
            .with_token(access_token.to_string())
            .post_playback_quality(report)
            .map_err(|e| e.to_string())
    }
}

/// Decides whether a checkpoint may be sent right now, so a burst of pause
/// clicks cannot turn into a burst of PUTs. Deterministic on purpose: the caller
/// passes `now`.
fn checkpoint_is_due(
    last: Option<&(String, Instant)>,
    video_id: &str,
    now: Instant,
    min_interval: Duration,
) -> bool {
    match last {
        Some((last_video, last_time)) if last_video == video_id => {
            now.saturating_duration_since(*last_time) >= min_interval
        }
        _ => true,
    }
}

#[derive(Debug)]
enum ReportCommand {
    AdultHubProgress {
        server_url: String,
        access_token: String,
        video_id: String,
        position_ms: u64,
        duration_ms: u64,
        is_played: bool,
    },
    /// One minimal quality report for a playback session that just ended,
    /// carrying the session it belongs to.
    PlaybackQualityWithAuth {
        server_url: String,
        access_token: String,
        report: adult_hub_client::PlaybackQualityReport,
    },
    /// Drained the commands sent so far; used by logout to wait a short, bounded
    /// time for the final progress write.
    Barrier(Sender<()>),
    Shutdown,
}

pub type PendingApiProgressRecord = (String, String, String, u64, u64, bool);

pub struct PlaybackReporter {
    server_auth: Arc<Mutex<Option<(String, String)>>>, // (base_url, access_token)
    command_tx: Sender<ReportCommand>,
    worker_handle: Option<JoinHandle<()>>,
    last_api_report_time: Arc<Mutex<Option<(String, Instant)>>>,
    pending_api_progress: Arc<Mutex<Option<PendingApiProgressRecord>>>,
    stop_signal: Arc<AtomicBool>,
}

impl PlaybackReporter {
    pub fn new() -> Self {
        Self::with_transport(Arc::new(HttpProgressTransport))
    }

    /// Builds a reporter with an explicit transport; the production path always
    /// uses [`HttpProgressTransport`].
    pub(crate) fn with_transport(transport: Arc<dyn ProgressTransport>) -> Self {
        let (command_tx, command_rx) = mpsc::channel::<ReportCommand>();
        let server_auth = Arc::new(Mutex::new(None));
        let last_api_report_time = Arc::new(Mutex::new(None));
        let pending_api_progress = Arc::new(Mutex::new(None));
        let stop_signal = Arc::new(AtomicBool::new(false));

        let worker_handle = {
            let stop_signal = stop_signal.clone();
            let worker_transport = transport.clone();

            thread::Builder::new()
                .name("playback-reporter".into())
                .spawn(move || worker_loop(command_rx, stop_signal, worker_transport))
                .map_err(|e| {
                    log::error!("Failed to spawn playback-reporter thread: {e}");
                    e
                })
                .ok()
        };

        Self {
            server_auth,
            command_tx,
            worker_handle,
            last_api_report_time,
            pending_api_progress,
            stop_signal,
        }
    }

    pub fn set_auth(&self, base_url: Option<String>, token: Option<String>) {
        let mut lock = self
            .server_auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match (base_url, token) {
            (Some(url), Some(tok)) if !url.trim().is_empty() && !tok.trim().is_empty() => {
                *lock = Some((url, tok));
            }
            _ => *lock = None,
        }
    }

    /// Flush a coalesced progress update if the reporter is due to send one.
    pub fn tick_periodic(&self) {
        self.tick_periodic_at(Instant::now());
    }

    /// [`tick_periodic`](Self::tick_periodic) with the caller's clock, so the
    /// coalescing window can be tested without waiting for it.
    pub(crate) fn tick_periodic_at(&self, now: Instant) {
        let should_flush = {
            let last = self
                .last_api_report_time
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            last.as_ref()
                .map(|(_, reported_at)| {
                    now.saturating_duration_since(*reported_at) >= PROGRESS_COALESCE_DELAY
                })
                .unwrap_or(true)
        };
        if should_flush {
            self.flush_pending_progress();
        }
    }

    /// Asynchronously reports watch progress to the Adult Hub server via a
    /// background worker.
    ///
    /// Ignores an unknown duration (0) and positions below 5 s, except when the
    /// play-through finished (`is_played`): a clip shorter than 5 s still has to
    /// be marked watched. Captures (server_url, access_token) in each queued
    /// command, and coalesces in-progress reports without blocking playback.
    pub fn report_api_progress(
        &self,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
        is_played: bool,
    ) {
        self.report_api_progress_at(
            video_id,
            position_ms,
            duration_ms,
            is_played,
            Instant::now(),
        );
    }

    /// [`report_api_progress`](Self::report_api_progress) with the caller's
    /// clock, so the coalescing decision is testable without sleeping.
    pub(crate) fn report_api_progress_at(
        &self,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
        is_played: bool,
        now: Instant,
    ) {
        let clean_id = video_id.trim();
        if clean_id.is_empty() {
            return;
        }
        if duration_ms == 0 {
            return;
        }
        if position_ms < MIN_REPORTED_POSITION_MS && !is_played {
            // Short clips report `is_played`; a mid-playback 2 s position is not
            // worth a write.
            return;
        }
        let auth = {
            let lock = self
                .server_auth
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lock.clone()
        };
        let Some((server_url, access_token)) = auth else {
            return;
        };

        if is_played {
            {
                let mut pending = self
                    .pending_api_progress
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *pending = None;
            }
            {
                let mut last = self
                    .last_api_report_time
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *last = Some((clean_id.to_string(), now));
            }
            let _ = self.command_tx.send(ReportCommand::AdultHubProgress {
                server_url,
                access_token,
                video_id: clean_id.to_string(),
                position_ms,
                duration_ms,
                is_played: true,
            });
            return;
        }

        let mut last_lock = self
            .last_api_report_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut pending_lock = self
            .pending_api_progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let should_send = match last_lock.as_ref() {
            Some((last_vid, last_time)) if last_vid == clean_id => {
                now.saturating_duration_since(*last_time) >= PROGRESS_COALESCE_DELAY
            }
            _ => true,
        };

        if should_send {
            *pending_lock = None;
            *last_lock = Some((clean_id.to_string(), now));
            let _ = self.command_tx.send(ReportCommand::AdultHubProgress {
                server_url,
                access_token,
                video_id: clean_id.to_string(),
                position_ms,
                duration_ms,
                is_played: false,
            });
        } else {
            *pending_lock = Some((
                server_url,
                access_token,
                clean_id.to_string(),
                position_ms,
                duration_ms,
                false,
            ));
        }
    }

    /// Sends a checkpoint right away (pause, explicit stop) instead of waiting
    /// for the periodic report. Repeats inside [`CHECKPOINT_MIN_INTERVAL`] are
    /// coalesced so a burst of pause clicks cannot become a burst of PUTs.
    pub fn report_progress_checkpoint(
        &self,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
        is_played: bool,
    ) {
        self.report_progress_checkpoint_at(
            video_id,
            position_ms,
            duration_ms,
            is_played,
            Instant::now(),
        );
    }

    /// [`report_progress_checkpoint`](Self::report_progress_checkpoint) with the
    /// caller's clock, so the burst window is testable without sleeping.
    pub(crate) fn report_progress_checkpoint_at(
        &self,
        video_id: &str,
        position_ms: u64,
        duration_ms: u64,
        is_played: bool,
        now: Instant,
    ) {
        let clean_id = video_id.trim();
        if clean_id.is_empty() || duration_ms == 0 {
            return;
        }
        // Queue the position first: even when the burst window forbids an
        // immediate write, the periodic tick still sends what is pending.
        self.report_api_progress_at(clean_id, position_ms, duration_ms, is_played, now);
        let due = {
            let last = self
                .last_api_report_time
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            checkpoint_is_due(last.as_ref(), clean_id, now, CHECKPOINT_MIN_INTERVAL)
        };
        if due {
            self.flush_pending_progress();
        }
    }

    /// Queues one quality report for the session that just ended. Silent when no
    /// session is signed in: the report belongs to the account that played.
    pub fn report_playback_quality(&self, report: adult_hub_client::PlaybackQualityReport) {
        let auth = {
            let lock = self
                .server_auth
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lock.clone()
        };
        let Some((server_url, access_token)) = auth else {
            return;
        };
        let _ = self
            .command_tx
            .send(ReportCommand::PlaybackQualityWithAuth {
                server_url,
                access_token,
                report,
            });
    }

    /// Waits at most `timeout` for the worker to drain everything queued so far.
    /// `false` means the deadline passed (or the worker is gone); the caller
    /// carries on regardless — a failing progress write must never block
    /// signing out or closing the app.
    pub fn flush_blocking(&self, timeout: Duration) -> bool {
        self.flush_pending_progress();
        let (ack_tx, ack_rx) = mpsc::channel();
        if self
            .command_tx
            .send(ReportCommand::Barrier(ack_tx))
            .is_err()
        {
            return false;
        }
        ack_rx.recv_timeout(timeout).is_ok()
    }

    pub fn flush_pending_progress(&self) {
        let pending = {
            let mut lock = self
                .pending_api_progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lock.take()
        };
        if let Some((server_url, access_token, video_id, position_ms, duration_ms, is_played)) =
            pending
        {
            {
                let mut last = self
                    .last_api_report_time
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *last = Some((video_id.clone(), Instant::now()));
            }
            let _ = self.command_tx.send(ReportCommand::AdultHubProgress {
                server_url,
                access_token,
                video_id,
                position_ms,
                duration_ms,
                is_played,
            });
        }
    }
}

impl Default for PlaybackReporter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PlaybackReporter {
    fn drop(&mut self) {
        self.stop_signal.store(true, Ordering::SeqCst);
        self.flush_pending_progress();
        let _ = self.command_tx.send(ReportCommand::Shutdown);
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    rx: Receiver<ReportCommand>,
    stop_signal: Arc<AtomicBool>,
    transport: Arc<dyn ProgressTransport>,
) {
    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if stop_signal.load(Ordering::SeqCst) {
                    break;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        match cmd {
            ReportCommand::Shutdown => break,
            ReportCommand::PlaybackQualityWithAuth {
                server_url,
                access_token,
                report,
            } => {
                if let Err(err) =
                    transport.post_playback_quality(&server_url, &access_token, &report)
                {
                    log::debug!("Playback quality report was not accepted: {}", err);
                }
            }
            ReportCommand::Barrier(ack) => {
                // Everything queued before the barrier has been written by now.
                let _ = ack.send(());
            }
            ReportCommand::AdultHubProgress {
                server_url,
                access_token,
                video_id,
                position_ms,
                duration_ms,
                is_played,
            } => {
                if let Err(err) = transport.put_watch_progress(
                    &server_url,
                    &access_token,
                    &video_id,
                    position_ms,
                    duration_ms,
                    is_played,
                ) {
                    log::warn!(
                        "Failed to report Adult Hub watch progress for {}: {}",
                        video_id,
                        err
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type ProgressServer = (
        String,
        Arc<Mutex<Vec<String>>>,
        Arc<Mutex<Vec<u64>>>,
        Arc<AtomicBool>,
        JoinHandle<()>,
    );

    fn spawn_progress_server() -> ProgressServer {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://127.0.0.1:{}", addr.port());

        let requests = Arc::new(Mutex::new(Vec::new()));
        let positions = Arc::new(Mutex::new(Vec::new()));
        let stop_server = Arc::new(AtomicBool::new(false));
        let requests_clone = requests.clone();
        let positions_clone = positions.clone();
        let stop_clone = stop_server.clone();

        let server_thread = thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            while !stop_clone.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        if n > 0 {
                            let req_str = String::from_utf8_lossy(&buf[..n]);
                            if let Some(first_line) = req_str.lines().next() {
                                requests_clone.lock().unwrap().push(first_line.to_string());
                            }
                            if let Some(body_start) = req_str.find("\r\n\r\n") {
                                let body = &req_str[body_start + 4..];
                                if let Ok(val) = serde_json::from_str::<serde_json::Value>(body)
                                    && let Some(pos) =
                                        val.get("position_seconds").and_then(|p| p.as_u64())
                                {
                                    positions_clone.lock().unwrap().push(pos);
                                }
                            }
                            let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        (server_url, requests, positions, stop_server, server_thread)
    }

    #[test]
    fn progress_reporting_sends_put_to_watch_endpoint() {
        let (server_url, requests, _positions, stop_server, server_thread) =
            spawn_progress_server();
        let reporter = PlaybackReporter::new();
        reporter.set_auth(Some(server_url), Some("mock_token".into()));

        reporter.report_api_progress("video-test-async", 20000, 60000, false);

        drop(reporter);
        stop_server.store(true, Ordering::SeqCst);
        let _ = server_thread.join();

        let requests = requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("PUT /api/v1/user/watch/video-test-async"));
    }

    #[test]
    fn progress_reporting_ignores_invalid_and_zero_position() {
        let (server_url, requests, _positions, stop_server, server_thread) =
            spawn_progress_server();
        let reporter = PlaybackReporter::new();
        reporter.set_auth(Some(server_url), Some("mock_token".into()));

        // 1. Zero position ignored
        reporter.report_api_progress("video-zero", 0, 60000, false);
        // 2. Position < 5s (4999 ms) ignored
        reporter.report_api_progress("video-sub5s", 4999, 60000, false);
        // 3. Unknown duration (0 ms) ignored
        reporter.report_api_progress("video-zerodur", 10000, 0, false);

        drop(reporter);
        stop_server.store(true, Ordering::SeqCst);
        let _ = server_thread.join();

        assert!(requests.lock().unwrap().is_empty());
    }

    #[test]
    fn progress_reporting_captures_token_across_account_switch() {
        let (server_url, requests, _positions, stop_server, server_thread) =
            spawn_progress_server();
        let reporter = PlaybackReporter::new();

        // Account 1 login
        reporter.set_auth(Some(server_url.clone()), Some("token_account_alpha".into()));
        reporter.report_api_progress("video-acc-1", 10000, 60000, false);

        // Account 2 switch
        reporter.set_auth(Some(server_url), Some("token_account_beta".into()));
        reporter.report_api_progress("video-acc-2", 12000, 60000, false);

        drop(reporter);
        stop_server.store(true, Ordering::SeqCst);
        let _ = server_thread.join();

        let requests = requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].starts_with("PUT /api/v1/user/watch/video-acc-1"));
        assert!(requests[1].starts_with("PUT /api/v1/user/watch/video-acc-2"));
    }

    #[test]
    fn progress_reporting_coalesces_updates() {
        let (server_url, _requests, positions, stop_server, server_thread) =
            spawn_progress_server();
        let reporter = PlaybackReporter::new();
        reporter.set_auth(Some(server_url), Some("mock_token".into()));

        // Rapid UI poll calls (5 calls in rapid succession)
        reporter.report_api_progress("video-coalesce", 5000, 60000, false);
        reporter.report_api_progress("video-coalesce", 5200, 60000, false);
        reporter.report_api_progress("video-coalesce", 5400, 60000, false);
        reporter.report_api_progress("video-coalesce", 5600, 60000, false);
        reporter.report_api_progress("video-coalesce", 5800, 60000, false);

        // Flush on drop
        drop(reporter);
        stop_server.store(true, Ordering::SeqCst);
        let _ = server_thread.join();

        let positions = positions.lock().unwrap().clone();
        assert!(positions.len() <= 2);
        assert_eq!(*positions.first().unwrap(), 5);
        if positions.len() == 2 {
            assert_eq!(*positions.last().unwrap(), 5);
        }
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use std::sync::Condvar;

    /// Release gate for the transport double: a write blocks until the test
    /// opens it, which replaces "the server is slow" without a single sleep.
    struct Gate {
        open: Mutex<bool>,
        opened: Condvar,
    }

    impl Gate {
        fn closed() -> Arc<Self> {
            Arc::new(Self {
                open: Mutex::new(false),
                opened: Condvar::new(),
            })
        }

        fn open(&self) {
            let mut open = self.open.lock().unwrap();
            *open = true;
            self.opened.notify_all();
        }

        fn wait(&self) {
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.opened.wait(open).unwrap();
            }
        }
    }

    /// One quality write: the session it names plus the two timing numbers it
    /// claims.
    type QualityWrite = (String, Option<u64>, Option<u64>);
    /// The same two numbers without the session id, for the assertions.
    type QualityTimings = Vec<(Option<u64>, Option<u64>)>;

    /// Transport double: records every write, can fail, and can hold a write
    /// until the test releases it.
    struct RecordingTransport {
        calls: Mutex<Vec<(String, u64, u64, bool)>>,
        quality_calls: Mutex<Vec<QualityWrite>>,
        fail: bool,
        gate: Option<Arc<Gate>>,
    }

    impl RecordingTransport {
        fn new(fail: bool) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                quality_calls: Mutex::new(Vec::new()),
                fail,
                gate: None,
            })
        }

        fn gated() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                quality_calls: Mutex::new(Vec::new()),
                fail: false,
                gate: Some(Gate::closed()),
            })
        }

        fn gate(&self) -> Arc<Gate> {
            self.gate.clone().expect("this transport is gated")
        }

        fn calls(&self) -> Vec<(String, u64, u64, bool)> {
            self.calls.lock().unwrap().clone()
        }

        fn quality_sessions(&self) -> Vec<String> {
            self.quality_calls
                .lock()
                .unwrap()
                .iter()
                .map(|(session_id, ..)| session_id.clone())
                .collect()
        }

        /// `first_frame_ms` and `playback_duration_ms` as they left the app.
        fn quality_timings(&self) -> QualityTimings {
            self.quality_calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, first_frame_ms, watched_ms)| (*first_frame_ms, *watched_ms))
                .collect()
        }
    }

    impl ProgressTransport for RecordingTransport {
        fn post_playback_quality(
            &self,
            _server_url: &str,
            _access_token: &str,
            report: &adult_hub_client::PlaybackQualityReport,
        ) -> Result<(), String> {
            self.quality_calls.lock().unwrap().push((
                report.session_id.clone(),
                report.first_frame_ms,
                report.playback_duration_ms,
            ));
            if self.fail {
                return Err("server rejected the report".into());
            }
            Ok(())
        }

        fn put_watch_progress(
            &self,
            _server_url: &str,
            _access_token: &str,
            video_id: &str,
            position_ms: u64,
            duration_ms: u64,
            is_played: bool,
        ) -> Result<(), String> {
            if let Some(gate) = &self.gate {
                // A blocked write is exactly the "server never answers" case,
                // expressed without a timeout race.
                gate.wait();
            }
            self.calls.lock().unwrap().push((
                video_id.to_string(),
                position_ms,
                duration_ms,
                is_played,
            ));
            if self.fail {
                return Err("server rejected the write".into());
            }
            Ok(())
        }
    }

    fn reporter_with(transport: &Arc<RecordingTransport>) -> PlaybackReporter {
        let reporter = PlaybackReporter::with_transport(transport.clone());
        reporter.set_auth(Some("http://hub.local".into()), Some("token-a".into()));
        reporter
    }

    /// A sink for one finished session: a fresh once-per-session guard plus the
    /// timeline of the movie that played.
    fn sink_for(
        watch: Arc<Mutex<crate::playback::WatchTimeline>>,
    ) -> crate::playback::PlaybackQualitySink {
        crate::playback::PlaybackQualitySink::new(Arc::new(AtomicBool::new(false)), None, watch)
    }

    /// A session that played for 40 s, saw its first frame after 1,2 s, and whose
    /// picture was on screen the whole time.
    fn forty_second_timeline(now: Instant) -> Arc<Mutex<crate::playback::WatchTimeline>> {
        use crate::playback::WatchInput;

        let watch = Arc::new(Mutex::new(crate::playback::WatchTimeline::default()));
        {
            let mut timeline = watch.lock().unwrap();
            timeline.begin_session(now);
            for index in 1..=400 {
                let at = now + Duration::from_millis(index * 100);
                // The picture appears at 1,2 s and never leaves the screen again.
                let input = WatchInput {
                    media_loaded: true,
                    presented: index >= 12,
                    ..Default::default()
                };
                timeline.observe(at, input, Some(now));
            }
        }
        watch
    }

    #[test]
    fn a_short_clip_is_marked_watched_although_it_ends_below_five_seconds() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);

        reporter.report_api_progress("clip-4s", 3_500, 4_000, true);
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        let calls = transport.calls();
        assert_eq!(calls.len(), 1, "is_played below 5 s reaches the server");
        assert_eq!(calls[0].0, "clip-4s");
        assert!(calls[0].3, "the clip is reported as played");

        // A mid-playback position below the threshold is still not worth a write.
        reporter.report_api_progress("clip-4s-mid", 3_500, 4_000, false);
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert_eq!(transport.calls().len(), 1);
    }

    #[test]
    fn a_pause_checkpoint_is_written_before_the_next_periodic_tick() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);

        reporter.report_progress_checkpoint("film", 120_000, 600_000, false);
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        let calls = transport.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, 120_000);
    }

    #[test]
    fn a_burst_of_pause_clicks_does_not_flood_the_server() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);
        // A caller-supplied clock, so the window is exact instead of "probably
        // less than 500 ms elapsed between two statements".
        let base = Instant::now();

        reporter.report_progress_checkpoint_at("film", 120_000, 600_000, false, base);
        reporter.report_progress_checkpoint_at(
            "film",
            121_000,
            600_000,
            false,
            base + Duration::from_millis(100),
        );
        reporter.report_progress_checkpoint_at(
            "film",
            122_000,
            600_000,
            false,
            base + Duration::from_millis(200),
        );
        assert!(reporter.flush_blocking(Duration::from_secs(2)));

        let calls = transport.calls();
        assert_eq!(
            calls.len(),
            2,
            "two writes for three clicks inside one window: {calls:?}"
        );
        assert_eq!(
            calls.last().map(|call| call.1),
            Some(122_000),
            "the newest position is the one that survives: {calls:?}"
        );

        // Outside the window a checkpoint is written immediately again.
        reporter.report_progress_checkpoint_at(
            "film",
            130_000,
            600_000,
            false,
            base + Duration::from_millis(1_500),
        );
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert_eq!(transport.calls().len(), 3);
        assert_eq!(transport.calls().last().map(|call| call.1), Some(130_000));
    }

    #[test]
    fn the_periodic_tick_honours_the_callers_clock() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);
        let base = Instant::now();

        reporter.report_api_progress_at("film", 60_000, 600_000, false, base);
        // Inside the coalescing window the tick sends nothing…
        reporter.tick_periodic_at(base + Duration::from_millis(100));
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert_eq!(transport.calls().len(), 1);

        // …and after it, the pending position is written.
        reporter.report_api_progress_at(
            "film",
            61_000,
            600_000,
            false,
            base + Duration::from_millis(100),
        );
        reporter.tick_periodic_at(base + Duration::from_secs(2));
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert_eq!(transport.calls().len(), 2);
        assert_eq!(transport.calls().last().map(|call| call.1), Some(61_000));
    }

    #[test]
    fn a_failing_final_write_does_not_block_logout() {
        let transport = RecordingTransport::new(true);
        let reporter = reporter_with(&transport);

        reporter.report_api_progress("film", 300_000, 600_000, false);
        let drained = reporter.flush_blocking(Duration::from_secs(2));

        assert!(drained, "the queue drained although the write failed");
        assert_eq!(
            transport.calls().len(),
            1,
            "the final progress was attempted exactly once"
        );
    }

    #[test]
    fn a_stalled_final_write_is_abandoned_after_the_deadline() {
        // The transport holds the write until the test releases it, so "the
        // server never answered" is expressed without sleeping: the only way
        // `flush_blocking` could succeed is if the blocked write finished.
        let transport = RecordingTransport::gated();
        let gate = transport.gate();
        let reporter = reporter_with(&transport);

        reporter.report_api_progress("film", 300_000, 600_000, false);
        let drained = reporter.flush_blocking(Duration::from_millis(20));
        assert!(
            !drained,
            "logout must not wait for a write the server never accepted"
        );

        // Releasing the write proves the loss was the deadline, not a broken
        // queue: the same reporter drains once the transport answers.
        gate.open();
        assert!(reporter.flush_blocking(Duration::from_secs(5)));
        assert_eq!(
            transport.calls().len(),
            1,
            "the write was attempted exactly once"
        );
    }

    #[test]
    fn the_checkpoint_window_is_decided_by_the_caller_clock() {
        let base = Instant::now();
        let last = ("film".to_string(), base);
        assert!(checkpoint_is_due(
            Some(&last),
            "film",
            base + Duration::from_millis(1_000),
            CHECKPOINT_MIN_INTERVAL
        ));
        assert!(!checkpoint_is_due(
            Some(&last),
            "film",
            base + Duration::from_millis(999),
            CHECKPOINT_MIN_INTERVAL
        ));
        assert!(
            checkpoint_is_due(Some(&last), "another-video", base, CHECKPOINT_MIN_INTERVAL),
            "a different video is never throttled by the previous one"
        );
        assert!(checkpoint_is_due(
            None,
            "film",
            base,
            CHECKPOINT_MIN_INTERVAL
        ));
    }

    #[test]
    fn one_quality_report_per_session_reaches_the_server() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);
        let sink = sink_for(forty_second_timeline(Instant::now()));

        let stats = adult_hub_player::PlaybackStats {
            width: Some(1920),
            stall_count: 2,
            total_stalled_duration_secs: 1.5,
            ..Default::default()
        };

        assert!(crate::playback::report_session_quality(
            &reporter, &stats, &sink
        ));
        // A second call for the same session must not send anything: no periodic
        // telemetry.
        assert!(!crate::playback::report_session_quality(
            &reporter, &stats, &sink
        ));

        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        let sessions = transport.quality_sessions();
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        let sent = &sessions[0];
        assert!(
            sent.len() == 36 && sent.chars().all(|c| c.is_ascii_hexdigit() || c == '-'),
            "backend would reject session id {sent}"
        );
        assert_eq!(
            transport.quality_timings(),
            vec![(Some(1_200), Some(38_800))],
            "the session's own timing has to travel with its id"
        );
    }

    #[test]
    fn an_empty_session_reports_nothing() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);
        let sink = sink_for(Arc::new(Mutex::new(
            crate::playback::WatchTimeline::default(),
        )));

        let stats = adult_hub_player::PlaybackStats::default();
        assert!(!crate::playback::report_session_quality(
            &reporter, &stats, &sink
        ));
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert!(transport.quality_sessions().is_empty());
    }

    /// A movie that played for 40 s without a single stall is the session the
    /// denominator is missing for: the player counters say nothing, the clock says
    /// otherwise, and the clock is what `compute_stalls_per_hour` needs.
    #[test]
    fn measured_watch_time_is_a_report_even_when_the_player_counters_stay_quiet() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);
        let sink = sink_for(forty_second_timeline(Instant::now()));

        let stats = adult_hub_player::PlaybackStats::default();
        assert!(crate::playback::report_session_quality(
            &reporter, &stats, &sink
        ));
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert_eq!(
            transport.quality_timings(),
            vec![(Some(1_200), Some(38_800))],
            "{:?}",
            transport.quality_sessions()
        );
    }

    /// A session that never got a picture on screen has no start latency. Zero
    /// would be the lie the backend cannot tell apart from a fast start.
    #[test]
    fn a_session_that_never_showed_a_frame_reports_no_start_latency() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);
        let now = Instant::now();
        let watch = Arc::new(Mutex::new(crate::playback::WatchTimeline::default()));
        {
            let mut timeline = watch.lock().unwrap();
            timeline.begin_session(now);
            for index in 1..=50 {
                timeline.observe(
                    now + Duration::from_millis(index * 100),
                    crate::playback::WatchInput::default(),
                    Some(now),
                );
            }
        }
        let sink = sink_for(watch);

        let stats = adult_hub_player::PlaybackStats {
            width: Some(1_920),
            ..Default::default()
        };
        assert!(crate::playback::report_session_quality(
            &reporter, &stats, &sink
        ));
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert_eq!(transport.quality_timings(), vec![(None, Some(0))]);
    }

    /// The timeline is read, not taken: the guard, not the measurement, is what
    /// makes a second end of the same session silent.
    #[test]
    fn two_ends_of_one_session_share_one_measurement() {
        let transport = RecordingTransport::new(false);
        let reporter = reporter_with(&transport);
        let watch = forty_second_timeline(Instant::now());
        let at_eof = sink_for(watch.clone());
        let at_sign_out = sink_for(watch);

        let stats = adult_hub_player::PlaybackStats {
            width: Some(1_920),
            stall_count: 2,
            total_stalled_duration_secs: 1.5,
            ..Default::default()
        };
        assert!(crate::playback::report_session_quality(
            &reporter, &stats, &at_eof
        ));
        assert!(
            !crate::playback::report_session_quality(&reporter, &stats, &at_sign_out),
            "one session, one report"
        );
        assert!(reporter.flush_blocking(Duration::from_secs(2)));
        assert_eq!(transport.quality_timings().len(), 1);
        assert_eq!(
            transport.quality_timings()[0],
            (Some(1_200), Some(38_800)),
            "and the single report carries the whole measurement"
        );
    }

    #[test]
    fn no_quality_report_is_queued_without_a_session() {
        let transport = RecordingTransport::new(false);
        let reporter = PlaybackReporter::with_transport(transport.clone());
        reporter.report_playback_quality(adult_hub_client::PlaybackQualityReport::new("x"));
        assert!(reporter.flush_blocking(Duration::from_millis(200)));
        assert!(transport.quality_sessions().is_empty());
    }
}
