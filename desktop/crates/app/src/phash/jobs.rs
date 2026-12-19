//! One phash job: its borrowed context, publishing and Resolver calls.

use super::PhashCoordinator;
use super::PhashUiStatus;
use super::coordinator::PollQueue;
use super::inputs::GenerationInputs;
use super::status::{is_active_state, is_success_state, is_terminal_state, status_key};
use crate::diagnostics::GLOBAL_LOG;
use adult_hub_client::{PhashGenerationResponse, PhashTransport, ResolverError};
use adult_hub_storage::{LocalStore, StoredPhashJob};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

/// What one phash job borrows while it runs, so the phases of `process_job` can
/// take it by reference instead of repeating a long argument list.
pub(super) struct PhashJobContext<'a> {
    pub(super) video_id: &'a str,
    pub(super) resolver_scope: &'a str,
    pub(super) resolver_url: &'a str,
    pub(super) token: Option<&'a str>,
    pub(super) store: &'a LocalStore,
    pub(super) client: &'a dyn PhashTransport,
    pub(super) statuses: &'a RwLock<HashMap<String, PhashUiStatus>>,
    pub(super) cancelled: &'a AtomicBool,
    /// The shared status-poll queue the job hands active tasks to.
    pub(super) poll_queue: &'a PollQueue,
    /// Set when a poll task was queued, so the job thread knows the in-flight
    /// key now belongs to the poller and must not be released on exit.
    pub(super) poll_enqueued: &'a Cell<bool>,
    /// Request generation the job started in. A poll queued here must not
    /// publish for a video or account the user has already left.
    pub(super) generation: u64,
}

pub(super) const SUPPORTED_DECODER_PROFILES: [&str; 2] =
    ["resolver-ffmpeg-stash-v2", "resolver-ffmpeg-v1"];

/// What `submit_generation_task` should do after one attempt.
pub(super) enum SubmitOutcome {
    /// The attempt settled the job and published its status.
    Handled,
    /// The Resolver provably never received the request, so it may be retried.
    Retryable { error_code: Option<u16> },
}

/// Publishes a UI status for the job.
pub(super) fn publish_phash_status(job: &PhashJobContext<'_>, status: PhashUiStatus) {
    if let Ok(mut map) = job.statuses.write() {
        map.insert(status_key(job.resolver_scope, job.video_id), status);
    }
}

/// Publishes a message-only UI status for the job.
pub(super) fn publish_phash_message(
    job: &PhashJobContext<'_>,
    message: impl Into<String>,
    terminal: bool,
) {
    publish_phash_status(
        job,
        PhashUiStatus {
            message: message.into(),
            terminal,
        },
    );
}

/// Polls an active stored job or republishes its terminal state. `true` means
/// the job is settled and `process_job` must stop.
pub(super) fn report_stored_job(
    job: &PhashJobContext<'_>,
    stored: Option<&StoredPhashJob>,
) -> bool {
    let Some(st) = stored else {
        return false;
    };

    if is_active_state(&st.state) {
        if let Some(ref job_id) = st.job_id {
            // The shared poll dispatcher owns the polling from here; the job
            // thread exits instead of sleeping in a poll loop.
            PhashCoordinator::enqueue_poll(job, job_id);
            return true;
        }
    }
    if is_terminal_state(&st.state) {
        publish_phash_status(job, PhashCoordinator::status_for(st));
        return true;
    }
    // A stored "unconfirmed" record (the POST went out, no answer came back)
    // must not be sent again: the Resolver may already own that task.
    if st.state.eq_ignore_ascii_case("unconfirmed") {
        publish_phash_status(job, PhashCoordinator::status_for(st));
        return true;
    }
    false
}

/// Announces the submit and records the job before the request goes out.
pub(super) fn announce_generation(job: &PhashJobContext<'_>, duration_us: u64) {
    publish_phash_message(job, "Sending task to Resolver", false);

    let _ = job.store.save_phash_job(&StoredPhashJob {
        resolver_scope: job.resolver_scope.to_string(),
        video_id: job.video_id.to_string(),
        job_id: None,
        state: "submitting".into(),
        error_code: None,
        duration_us: Some(duration_us),
        updated_at: 0,
        poll_count: 0,
        observing_since_ms: 0,
    });
}

/// Attempts the submit, retrying only a request the Resolver provably never
/// received. Every other outcome — rejected session, missing route, 429, 5xx,
/// timeout, redirect — may already have created a job, so re-sending it could
/// duplicate the task; those are recorded as unconfirmed instead.
pub(super) fn submit_generation_task(job: &PhashJobContext<'_>, inputs: &GenerationInputs<'_>) {
    let mut last_error_code: Option<u16> = None;
    for attempt in 0..3 {
        if job.cancelled.load(Ordering::SeqCst) {
            return;
        }

        match submit_generation_attempt(job, inputs) {
            SubmitOutcome::Handled => return,
            SubmitOutcome::Retryable { error_code } => {
                if let Some(code) = error_code {
                    last_error_code = Some(code);
                }
            }
        }

        if attempt < 2 {
            thread::sleep(Duration::from_millis(1000 * (attempt + 1) as u64));
        }
    }

    let msg: String = if let Some(c) = last_error_code {
        format!("Resolver unavailable (HTTP {c}); task will retry when opened again")
    } else {
        "Resolver unavailable; task will retry when opened again".into()
    };
    publish_phash_message(job, msg, false);
}

/// Sends one generation request and applies its outcome.
pub(super) fn submit_generation_attempt(
    job: &PhashJobContext<'_>,
    inputs: &GenerationInputs<'_>,
) -> SubmitOutcome {
    match job.client.generate_phash(
        job.resolver_url,
        inputs.token,
        job.video_id,
        inputs.duration_us,
    ) {
        Ok(response) => {
            handle_generate_response(job, inputs, response);
            SubmitOutcome::Handled
        }
        Err(ResolverError::Auth(code)) => {
            let _ = job.store.remove_phash_job(job.resolver_scope, job.video_id);
            publish_phash_message(job, "Adult Hub authorization was rejected", false);
            GLOBAL_LOG.i(
                "PlaybackPhash",
                &format!("enqueue request failed (HTTP {code})"),
            );
            SubmitOutcome::Handled
        }
        Err(ResolverError::NotFound) => {
            // The Resolver serves no pHash route (older build, or the feature is
            // switched off). That is not a task failure: forget the record and
            // say so, without spending a retry.
            let _ = job.store.remove_phash_job(job.resolver_scope, job.video_id);
            publish_phash_message(
                job,
                "Resolver does not offer video matching (HTTP 404)",
                false,
            );
            SubmitOutcome::Handled
        }
        Err(ResolverError::Conflict) => {
            let _ = job.store.save_phash_job(&StoredPhashJob {
                resolver_scope: job.resolver_scope.to_string(),
                video_id: job.video_id.to_string(),
                job_id: None,
                state: "failed".into(),
                error_code: Some("terminal_job".into()),
                duration_us: Some(inputs.duration_us),
                updated_at: 0,
                poll_count: 0,
                observing_since_ms: 0,
            });
            publish_phash_message(
                job,
                "This video matching task failed earlier; retry it from Resolver tasks",
                true,
            );
            SubmitOutcome::Handled
        }
        Err(error) => {
            let error_code = match &error {
                ResolverError::Status(code, _) => Some(*code),
                _ => None,
            };
            if error.is_safe_to_resend() {
                // The connection never opened, so this request cannot have
                // created a job: trying again costs nothing.
                GLOBAL_LOG.i("PlaybackPhash", &format!("enqueue request retry: {error}"));
                return SubmitOutcome::Retryable { error_code };
            }
            // 401/403/429/5xx, timeout, redirect or an unreadable answer: the
            // Resolver may already own this task. Record it as unconfirmed so
            // no later run sends the POST again, and keep the record so the UI
            // can say what happened.
            GLOBAL_LOG.i(
                "PlaybackPhash",
                &format!("enqueue result unconfirmed ({error}); not re-sending"),
            );
            let _ = job.store.save_phash_job(&StoredPhashJob {
                resolver_scope: job.resolver_scope.to_string(),
                video_id: job.video_id.to_string(),
                job_id: None,
                state: "unconfirmed".into(),
                error_code: error_code.map(|code| code.to_string()),
                duration_us: Some(inputs.duration_us),
                updated_at: 0,
                poll_count: 0,
                observing_since_ms: 0,
            });
            publish_phash_message(
                job,
                "Resolver did not confirm the task; it will not be re-sent",
                false,
            );
            SubmitOutcome::Handled
        }
    }
}

/// Applies a successful submit response: records the job and either polls it or
/// publishes a status.
pub(super) fn handle_generate_response(
    job: &PhashJobContext<'_>,
    inputs: &GenerationInputs<'_>,
    mut response: PhashGenerationResponse,
) {
    if !response.ok {
        let _ = job.store.remove_phash_job(job.resolver_scope, job.video_id);
        publish_phash_message(job, "Resolver rejected the video matching task", false);
        return;
    }

    if let Some(job_id) = response.job_id.take() {
        record_accepted_generation(job, inputs, &response, job_id);
    } else if response.already_computed
        || response
            .state
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("done"))
    {
        let _ = job.store.save_phash_job(&StoredPhashJob {
            resolver_scope: job.resolver_scope.to_string(),
            video_id: job.video_id.to_string(),
            job_id: None,
            state: "done".into(),
            error_code: None,
            duration_us: Some(inputs.duration_us),
            updated_at: 0,
            poll_count: 0,
            observing_since_ms: 0,
        });
        publish_phash_message(job, "Video matching complete", true);
    } else {
        let _ = job.store.remove_phash_job(job.resolver_scope, job.video_id);
        publish_phash_message(job, "Resolver returned no task ID", false);
    }
}

/// Stores an accepted job, then polls it, marks it done, or reports its state.
pub(super) fn record_accepted_generation(
    job: &PhashJobContext<'_>,
    inputs: &GenerationInputs<'_>,
    response: &PhashGenerationResponse,
    job_id: String,
) {
    let state = response.state.clone().unwrap_or_else(|| "queued".into());
    let rec = StoredPhashJob {
        resolver_scope: job.resolver_scope.to_string(),
        video_id: job.video_id.to_string(),
        job_id: Some(job_id.clone()),
        state: state.clone(),
        error_code: response.error_code.clone(),
        duration_us: Some(inputs.duration_us),
        updated_at: 0,
        poll_count: 0,
        observing_since_ms: 0,
    };
    let _ = job.store.save_phash_job(&rec);

    if response.already_computed || is_success_state(&state) {
        let done_rec = StoredPhashJob {
            state: "done".into(),
            ..rec
        };
        let _ = job.store.save_phash_job(&done_rec);
        publish_phash_message(job, "Video matching complete", true);
    } else if is_active_state(&state) || state.is_empty() {
        PhashCoordinator::enqueue_poll(job, &job_id);
    } else {
        publish_phash_status(job, PhashCoordinator::status_for(&rec));
    }
}
