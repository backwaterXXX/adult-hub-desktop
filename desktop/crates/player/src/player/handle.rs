//! The player handle, its media loading path and the transport controls.

use super::events::{SendHandle, event_loop};
use super::mpv_api::error_string;
use super::*;
use crate::sys;
use std::ffi::CString;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub id: i64,
    pub kind: TrackKind,
    pub title: String,
    pub language: Option<String>,
    pub codec: Option<String>,
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Audio,
    Subtitle,
}

pub struct Player {
    pub(super) api: Arc<sys::MpvApi>,
    pub(super) handle: *mut sys::mpv_handle,
    pub(super) events: Receiver<PlayerEvent>,
    pub(super) event_thread: Option<JoinHandle<()>>,
    pub(super) quit: Arc<AtomicBool>,
    pub(super) last_load: Mutex<Option<LoadRequest>>,
    pub(super) load_generation: AtomicU64,
    /// Set when a recovery reopen reaches libmpv, cleared by the first event
    /// that concludes the attempt. The `EndFile { stop }` observed while it is
    /// set is the old file's teardown, not the viewer closing the window.
    pub(super) reopen_pending: Arc<AtomicBool>,
    pub(super) active_profile: Mutex<BufferProfile>,
    /// The exact buffer values last written for the current stream, so a reload of the
    /// same material keeps them instead of falling back to the profile's own numbers.
    pub(super) installed_buffer: Mutex<Option<EffectiveBuffer>>,
    pub(super) last_seek: Mutex<Option<Instant>>,
    pub(super) last_load_time: Mutex<Option<Instant>>,
    pub(super) stall_summary: Mutex<StallSummary>,
    pub(super) seek_resume_summary: Mutex<SeekResumeSummary>,
    pub(super) transfer_sampler: Mutex<Option<(Instant, u64, Option<f64>)>>,
    pub(super) current_quality: Mutex<Option<String>>,
}

// SAFETY: libmpv client API is documented as safe to call from multiple threads.
// All client API calls on the same mpv_handle are synchronized internally by libmpv.
unsafe impl Send for Player {}
unsafe impl Sync for Player {}

impl Player {
    /// Creates a player whose video is rendered into an embedded OpenGL texture
    /// via the libmpv render API.
    pub fn new() -> Result<Self> {
        Self::with_video_output(Some("libmpv"), Some("opengl"))
    }

    /// Creates a player that opens its own top-level video window. Used when
    /// the application UI cannot provide a shared OpenGL context, so video
    /// rendering is fully independent of the UI renderer. Leaving `vo` at the
    /// mpv default keeps its own fallback chain (GPU context -> legacy VOs)
    /// intact; newer mpv releases no longer accept an explicit "auto" value.
    pub fn new_native_video() -> Result<Self> {
        Self::with_video_output(None, None)
    }

    fn with_video_output(vo: Option<&str>, gpu_api: Option<&str>) -> Result<Self> {
        let api = Arc::new(sys::MpvApi::load()?);
        let handle = unsafe { (api.mpv_create)() };
        if handle.is_null() {
            return Err(PlayerError::Mpv("mpv_create returned null".into()));
        }

        // Isolated playback: never inherit the user's mpv configuration,
        // scripts or key bindings.
        let hwdec_mode = std::env::var("ADULT_HUB_HWDEC").unwrap_or_else(|_| "auto-copy".into());
        let ao_mode = std::env::var("ADULT_HUB_AO").ok();
        let ao_pcm_file = std::env::var("ADULT_HUB_AO_PCM_FILE").ok();
        let initial_profile = BufferProfile::Standard;
        let mut options: Vec<(&str, &str)> = vec![
            ("config", "no"),
            ("load-scripts", "no"),
            ("input-default-bindings", "no"),
            ("osc", "no"),
            ("terminal", "no"),
            ("idle", "yes"),
            ("hwdec", hwdec_mode.as_str()),
            ("audio-fallback-to-null", "yes"),
            ("keep-open", "no"),
            ("audio-client-name", "Adult Hub Desktop"),
            ("title", "Adult Hub Desktop"),
            ("msg-level", "all=warn"),
            ("tone-mapping", "auto"),
            ("target-colorspace-hint", "no"),
            ("target-trc", "srgb"),
            ("cache", "yes"),
            ("cache-pause", "yes"),
            ("cache-pause-initial", "no"),
            ("cache-pause-wait", initial_profile.cache_pause_wait()),
            ("demuxer-max-bytes", initial_profile.demuxer_max_bytes()),
            (
                "demuxer-max-back-bytes",
                initial_profile.demuxer_max_back_bytes(),
            ),
            (
                "demuxer-readahead-secs",
                initial_profile.demuxer_readahead_secs(),
            ),
            ("cache-secs", initial_profile.cache_secs()),
            ("force-seekable", "yes"),
            ("vd-lavc-threads", "0"),
            ("hr-seek", "yes"),
            ("video-sync", "audio"),
        ];
        if let Some(vo) = vo {
            options.push(("vo", vo));
        }
        if let Some(api_name) = gpu_api {
            options.push(("gpu-api", api_name));
        }
        for (name, value) in options {
            if let Err(error) = unsafe { set_option_raw(&api, handle, name, value) } {
                unsafe { (api.mpv_terminate_destroy)(handle) };
                return Err(error);
            }
        }

        if let Some(ao) = &ao_mode {
            if let Err(error) = unsafe { set_option_raw(&api, handle, "ao", ao.as_str()) } {
                unsafe { (api.mpv_terminate_destroy)(handle) };
                return Err(error);
            }
        }
        if let Some(pcm_file) = &ao_pcm_file {
            if let Err(error) =
                unsafe { set_option_raw(&api, handle, "ao-pcm-file", pcm_file.as_str()) }
            {
                unsafe { (api.mpv_terminate_destroy)(handle) };
                return Err(error);
            }
        }

        let status = unsafe { (api.mpv_initialize)(handle) };
        if status < 0 {
            let message = unsafe { error_string(&api, status) };
            unsafe { (api.mpv_terminate_destroy)(handle) };
            return Err(PlayerError::Mpv(message));
        }

        let log_level = CString::new("warn").expect("static log level has no NUL bytes");
        unsafe {
            (api.mpv_request_log_messages)(handle, log_level.as_ptr());
        }

        let (sender, events) = mpsc::channel();
        let quit = Arc::new(AtomicBool::new(false));
        let reopen_pending = Arc::new(AtomicBool::new(false));
        let event_thread = {
            let api_thread = Arc::clone(&api);
            let quit_thread = Arc::clone(&quit);
            let reopen_thread = Arc::clone(&reopen_pending);
            let handle_thread = SendHandle(handle);
            match std::thread::Builder::new()
                .name("mpv-events".into())
                .spawn(move || {
                    event_loop(
                        api_thread,
                        handle_thread,
                        sender,
                        quit_thread,
                        reopen_thread,
                    )
                }) {
                Ok(thread) => thread,
                Err(error) => {
                    unsafe { (api.mpv_terminate_destroy)(handle) };
                    return Err(PlayerError::Mpv(format!(
                        "cannot start event thread: {error}"
                    )));
                }
            }
        };

        Ok(Self {
            api,
            handle,
            events,
            event_thread: Some(event_thread),
            quit,
            last_load: Mutex::new(None),
            load_generation: AtomicU64::new(0),
            reopen_pending,
            active_profile: Mutex::new(initial_profile),
            installed_buffer: Mutex::new(None),
            last_seek: Mutex::new(None),
            last_load_time: Mutex::new(None),
            stall_summary: Mutex::new(StallSummary::default()),
            seek_resume_summary: Mutex::new(SeekResumeSummary::default()),
            transfer_sampler: Mutex::new(None),
            current_quality: Mutex::new(None),
        })
    }

    pub fn events(&self) -> &Receiver<PlayerEvent> {
        &self.events
    }

    pub fn load(&self, url: &str, headers: &[String]) -> Result<()> {
        self.load_with_start(url, headers, None)
    }

    pub fn load_with_start(
        &self,
        url: &str,
        headers: &[String],
        start_position: Option<f64>,
    ) -> Result<()> {
        if url.trim().is_empty() {
            return Err(PlayerError::InvalidArgument("empty media URL".into()));
        }
        let request = LoadRequest {
            url: url.to_owned(),
            headers: headers.to_vec(),
            start_position,
            credentials_changed: false,
        };
        let mut last = self
            .last_load
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.issue_load(&request)?;
        *last = Some(request);
        self.load_generation.fetch_add(1, Ordering::SeqCst);
        self.reopen_pending.store(false, Ordering::Release);
        Ok(())
    }

    pub fn load_generation(&self) -> u64 {
        self.load_generation.load(Ordering::SeqCst)
    }

    /// True while a recovery reopen (retry or rotated credentials) is in
    /// flight: the `EndFile { stop }` libmpv emits for the replaced file
    /// carries this marker, so the polling stop branch can tell a reopen's
    /// own teardown apart from the viewer closing the window.
    pub fn reopen_pending(&self) -> bool {
        self.reopen_pending.load(Ordering::Acquire)
    }

    /// Consume the marker; the stop observed now is the reopen's teardown.
    pub fn take_reopen_pending(&self) -> bool {
        self.reopen_pending.swap(false, Ordering::AcqRel)
    }

    /// Settle the marker without treating a stop as a reopen teardown.
    pub fn clear_reopen_pending(&self) {
        self.reopen_pending.store(false, Ordering::Release);
    }

    /// Update the remembered headers only for the authorized source and token.
    pub fn rotate_stream_bearer(
        &self,
        previous: &str,
        updated: &str,
        allows_url: impl FnOnce(&str) -> bool,
    ) {
        let mut last = self
            .last_load
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(request) = last.as_mut()
            && allows_url(&request.url)
        {
            request.replace_bearer(previous, updated);
        }
    }

    pub fn stream_credentials_changed(&self) -> bool {
        self.last_load
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|request| request.credentials_changed)
    }

    /// Reopen the current media with its latest headers at a known position.
    pub fn retry_current_at(&self, position_seconds: f64) -> Result<()> {
        let mut last = self
            .last_load
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let source = last
            .as_mut()
            .ok_or_else(|| PlayerError::InvalidArgument("no media source to retry".into()))?;
        self.reopen_at(source, position_seconds)
    }

    fn reopen_at(&self, source: &mut LoadRequest, position: f64) -> Result<()> {
        let request = reopened_request(source, position, self.duration());
        // A reopen tears the demuxer down and refetches the stream at an offset, so
        // mpv reports `idle-active`, `eof-reached` and `time-pos = 0` for a moment
        // exactly like a seek does. `issue_load` clears `last_seek` because a fresh
        // load is not one, so the stamp has to happen after it; without it the
        // `SEEK_SETTLE_WINDOW` guards in the polling handlers are dead code for
        // every retry and every token-rotated seek.
        let was_paused = self.is_paused();
        if let Err(error) = self.issue_load(&request) {
            if was_paused {
                // A loadfile the command layer rejected leaves the old file
                // playing; a retry that never got issued must not steal the
                // viewer's pause with it.
                let _ = self.set_pause(true);
            }
            return Err(error);
        }
        *self
            .last_seek
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        // The rotated headers are on the wire from here on, whether or not the
        // pause write that follows succeeds.
        source.credentials_changed = false;
        self.reopen_pending.store(true, Ordering::Release);
        if was_paused {
            // `issue_load` always arms playback; a recovery reopen owes the viewer
            // the pause state the stream had before it dropped.
            self.set_pause(true)?;
        }
        Ok(())
    }

    fn reopen_with_rotated_credentials(&self, position: f64) -> Result<bool> {
        let mut last = self
            .last_load
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(source) = last.as_mut().filter(|request| request.credentials_changed) else {
            return Ok(false);
        };
        self.reopen_at(source, position)?;
        Ok(true)
    }

    pub fn is_mpv_at_least_0_38(&self) -> bool {
        let version_str = self.get_string("mpv-version").unwrap_or_default();
        let s = version_str
            .trim()
            .strip_prefix("mpv ")
            .unwrap_or(version_str.trim());
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.');
        if let (Some(major_str), Some(minor_str)) = (parts.next(), parts.next()) {
            if let (Ok(major), Ok(minor)) = (
                major_str.parse::<u32>(),
                minor_str
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .unwrap_or("0")
                    .parse::<u32>(),
            ) {
                return major > 0 || minor >= 38;
            }
        }
        true
    }

    fn issue_load(&self, request: &LoadRequest) -> Result<()> {
        if request.url.trim().is_empty() {
            return Err(PlayerError::InvalidArgument("empty media URL".into()));
        }
        *self
            .last_load_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        self.reset_stall_stats();
        *self
            .last_seek
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .seek_resume_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = SeekResumeSummary::default();
        *self
            .transfer_sampler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let active_prof = *self
            .active_profile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Loading is not a change of buffer policy: the start path narrows the player to
        // the server's ceiling and only then hands the file to mpv, and a seek that
        // reopens or a recovery retry reloads the same material at the same bitrate.
        let reload = EffectiveBuffer::for_stream_reload(
            self.installed_buffer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref(),
            active_prof,
        );
        let _ = self.set_buffer_params(active_prof, &reload);
        if let Err(e) = self.set_property_string("http-header-fields", &request.headers.join(",")) {
            return Err(PlayerError::Mpv(format!(
                "operation: set http headers, stage: mpv_set_property_string, detail: {e}"
            )));
        }
        let _ = self.set_pause(false);
        if let Some(seconds) = request.start_position {
            if seconds > 0.0 {
                let _ = self.set_property_string("start", &format!("{seconds:.3}"));
            } else {
                let _ = self.set_property_string("start", "none");
            }
        } else {
            let _ = self.set_property_string("start", "none");
        }
        let result = match request.start_position {
            Some(seconds) if seconds > 0.0 => {
                let start_opt = format!("start={seconds:.3}");
                if self.is_mpv_at_least_0_38() {
                    match self.command(&["loadfile", &request.url, "replace", "-1", &start_opt]) {
                        Ok(()) => Ok(()),
                        Err(_) => self.command(&["loadfile", &request.url, "replace", &start_opt]),
                    }
                } else {
                    match self.command(&["loadfile", &request.url, "replace", &start_opt]) {
                        Ok(()) => Ok(()),
                        Err(_) => {
                            self.command(&["loadfile", &request.url, "replace", "-1", &start_opt])
                        }
                    }
                }
            }
            _ => self.command(&["loadfile", &request.url, "replace"]),
        };
        result.map_err(|e| {
            let sanitized_url = sanitize_media_url(&request.url);
            let has_start = request
                .start_position
                .map(|s| format!("start={s:.3}s"))
                .unwrap_or_else(|| "none".into());
            PlayerError::Mpv(format!(
                "operation: load media stream, stage: mpv loadfile command, start_pos: {has_start}, target: {sanitized_url}, detail: {e}"
            ))
        })
    }

    pub fn stop(&self) -> Result<()> {
        self.command(&["stop"])
    }

    pub fn set_pause(&self, paused: bool) -> Result<()> {
        self.set_property_string("pause", if paused { "yes" } else { "no" })
    }

    pub fn is_paused(&self) -> bool {
        self.get_string("pause").as_deref() == Some("yes")
    }

    pub fn toggle_pause(&self) -> Result<bool> {
        let paused = !self.is_paused();
        self.set_pause(paused)?;
        Ok(paused)
    }

    pub fn seek_absolute(&self, seconds: f64) -> Result<()> {
        *self
            .last_seek
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        if self.reopen_with_rotated_credentials(seconds)? {
            return Ok(());
        }
        self.set_property_string("time-pos", &format!("{seconds:.3}"))
    }

    pub fn seek_relative(&self, seconds: f64) -> Result<()> {
        *self
            .last_seek
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        let target = self.position().unwrap_or(0.0) + seconds;
        if self.reopen_with_rotated_credentials(target)? {
            return Ok(());
        }
        self.command(&["seek", &format!("{seconds:.3}"), "relative"])
    }

    pub fn last_seek_time(&self) -> Option<Instant> {
        *self
            .last_seek
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn last_load_time(&self) -> Option<Instant> {
        *self
            .last_load_time
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn update_stall_summary(&self, count: u32, total_dur: f64, diag: Option<String>) {
        let mut s = self
            .stall_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.stall_count = count;
        s.total_stalled_duration_secs = total_dur;
        s.last_stall_diagnosis = diag;
    }

    pub fn update_seek_resume_summary(&self, count: u32, total_ms: f64, last_ms: Option<f64>) {
        let mut s = self
            .seek_resume_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.count = count;
        s.total_ms = total_ms;
        s.last_ms = last_ms;
    }

    pub fn reset_stall_stats(&self) {
        let mut s = self
            .stall_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *s = StallSummary::default();
    }

    pub fn position(&self) -> Option<f64> {
        self.get_f64("time-pos")
    }

    pub fn duration(&self) -> Option<f64> {
        self.get_f64("duration")
    }

    pub fn volume(&self) -> Option<f64> {
        self.get_f64("volume")
    }

    pub fn set_volume(&self, volume: f64) -> Result<()> {
        self.set_property_string("volume", &format!("{:.1}", volume.clamp(0.0, 130.0)))
    }

    pub fn is_muted(&self) -> bool {
        self.get_string("mute").as_deref() == Some("yes")
    }

    pub fn set_muted(&self, muted: bool) -> Result<()> {
        self.set_property_string("mute", if muted { "yes" } else { "no" })
    }

    pub fn set_speed(&self, speed: f64) -> Result<()> {
        self.set_property_string("speed", &format!("{:.2}", speed.clamp(0.25, 4.0)))
    }

    /// `None` restores automatic aspect handling.
    pub fn set_aspect_override(&self, aspect: Option<&str>) -> Result<()> {
        match aspect {
            Some(value) => self.set_property_string("video-aspect-override", value),
            None => self.set_property_string("video-aspect-override", "no"),
        }
    }

    pub fn tracks(&self) -> Vec<Track> {
        let Some(raw) = self.get_string("track-list") else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Vec::new();
        };
        let Some(items) = value.as_array() else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| {
                let kind = match item.get("type")?.as_str()? {
                    "audio" => TrackKind::Audio,
                    "sub" => TrackKind::Subtitle,
                    _ => return None,
                };
                Some(Track {
                    id: item.get("id")?.as_i64()?,
                    kind,
                    title: item
                        .get("title")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    language: item
                        .get("lang")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned),
                    codec: item
                        .get("codec")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned),
                    selected: item
                        .get("selected")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
                })
            })
            .collect()
    }

    pub fn set_audio_track(&self, id: Option<i64>) -> Result<()> {
        self.set_property_string(
            "aid",
            &id.map(|id| id.to_string()).unwrap_or_else(|| "no".into()),
        )
    }

    pub fn set_subtitle_track(&self, id: Option<i64>) -> Result<()> {
        self.set_property_string(
            "sid",
            &id.map(|id| id.to_string()).unwrap_or_else(|| "no".into()),
        )
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Release);
        if let Some(thread) = self.event_thread.take() {
            let _ = thread.join();
        }
        unsafe { (self.api.mpv_terminate_destroy)(self.handle) };
    }
}

pub(super) fn clamp_reopen_position(position: f64, duration: Option<f64>) -> f64 {
    if !position.is_finite() {
        return 0.0;
    }
    let limit = duration
        .filter(|duration| duration.is_finite() && *duration > 0.0)
        .unwrap_or(f64::MAX);
    position.clamp(0.0, limit)
}

/// The request a reopen of the current source sends: the same URL and the
/// same headers (so the bound `X-Playback-Session-Id` and the bearer survive),
/// with the resume position clamped to the known duration.
pub(super) fn reopened_request(
    source: &LoadRequest,
    position: f64,
    duration: Option<f64>,
) -> LoadRequest {
    let mut request = source.clone();
    request.start_position = Some(clamp_reopen_position(position, duration));
    request
}

unsafe fn set_option_raw(
    api: &sys::MpvApi,
    handle: *mut sys::mpv_handle,
    name: &str,
    value: &str,
) -> Result<()> {
    let name = CString::new(name)
        .map_err(|_| PlayerError::InvalidArgument("option name contains NUL".into()))?;
    let value = CString::new(value)
        .map_err(|_| PlayerError::InvalidArgument("option value contains NUL".into()))?;
    let status = unsafe { (api.mpv_set_option_string)(handle, name.as_ptr(), value.as_ptr()) };
    if status < 0 {
        return Err(PlayerError::Mpv(unsafe { error_string(api, status) }));
    }
    Ok(())
}

impl Player {
    pub fn load_request(&self, request: &LoadRequest) -> Result<()> {
        self.load_with_start(&request.url, &request.headers, request.start_position)
    }
}
