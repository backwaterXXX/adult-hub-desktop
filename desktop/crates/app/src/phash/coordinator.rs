//! The coordinator that owns job state and drives one job end to end.

use super::PhashUiStatus;
use super::budget::{BudgetEnd, PollBudget, budget_end_message, may_observe};
use super::ids::adult_hub_video_id;
use super::inputs::resolve_generation_inputs;
use super::jobs::{
    PhashJobContext, SUPPORTED_DECODER_PROFILES, announce_generation, report_stored_job,
    submit_generation_task,
};
use super::status::{is_active_state, is_success_state, make_resolver_scope, status_key};
use crate::diagnostics::GLOBAL_LOG;
use adult_hub_client::{PhashTransport, ResolverClient, ResolverError, TvItem};
use adult_hub_storage::{LocalStore, StoredPhashJob};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::Instant;

/// Unix milliseconds, used for the persisted observation budget so it keeps
/// running across restarts (`Instant` cannot be stored).
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// One job waiting for its next status poll.
pub(super) struct PendingPoll {
    video_id: String,
    job_id: String,
    resolver_scope: String,
    resolver_url: String,
    token: String,
    /// Poll counters, kept across restarts through the stored record.
    budget: PollBudget,
    /// Request generation this task belongs to. A task queued before the user
    /// switched video (or switched account) must not publish anything.
    generation: u64,
    due: Instant,
}

/// True while `generation` is still the one the client is working for.
pub(super) fn is_current_generation(task_generation: u64, current: u64) -> bool {
    task_generation == current
}

/// Work queue for the single status-poll dispatcher thread. Job threads push
/// here instead of each owning a poll loop, so resuming every stored job can
/// never fan out into hundreds of sleeping threads.
pub(super) struct PollQueue {
    state: Mutex<Vec<PendingPoll>>,
    ready: Condvar,
}

impl PollQueue {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(Vec::new()),
            ready: Condvar::new(),
        }
    }

    fn push(&self, task: PendingPoll) {
        if let Ok(mut state) = self.state.lock() {
            state.push(task);
            drop(state);
            self.ready.notify_all();
        }
    }

    /// Blocks until a task is due, then removes and returns it.
    fn next_due(&self) -> PendingPoll {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let now = Instant::now();
            if let Some(index) = state
                .iter()
                .enumerate()
                .min_by_key(|(_, task)| task.due)
                .map(|(index, _)| index)
            {
                if state[index].due <= now {
                    return state.remove(index);
                }
                let wait = state[index].due - now;
                let (guard, _) = self
                    .ready
                    .wait_timeout(state, wait)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state = guard;
                continue;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// What the shared state of one status poll is.
struct PollerDeps {
    store: Arc<LocalStore>,
    client: Arc<dyn PhashTransport>,
    statuses: Arc<RwLock<HashMap<String, PhashUiStatus>>>,
    cancelled: Arc<AtomicBool>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    generation: Arc<AtomicU64>,
}

enum PollOutcome {
    /// The job settled (or was cancelled); its in-flight key is released.
    Done,
    /// Still active; poll again after `task.budget.backoff()`.
    Reschedule,
}

pub struct PhashCoordinator {
    store: Arc<LocalStore>,
    resolver_client: Arc<ResolverClient>,
    phash_transport: Arc<dyn PhashTransport>,
    resolver_base_url: Arc<Mutex<String>>,
    resolver_scope: Arc<Mutex<String>>,
    auth_token: Arc<Mutex<Option<String>>>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    job_statuses: Arc<RwLock<HashMap<String, PhashUiStatus>>>,
    cancelled: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    poll_queue: Arc<PollQueue>,
}

impl PhashCoordinator {
    pub fn new(
        store: Arc<LocalStore>,
        resolver_client: Arc<ResolverClient>,
        resolver_base_url: String,
        auth_token: Option<String>,
    ) -> Arc<Self> {
        let resolver_scope = make_resolver_scope(&resolver_base_url, auth_token.as_deref());
        let poll_queue = Arc::new(PollQueue::new());
        let transport: Arc<dyn PhashTransport> = resolver_client.clone();
        let coordinator = Arc::new(Self {
            store,
            resolver_client,
            phash_transport: transport,
            resolver_base_url: Arc::new(Mutex::new(resolver_base_url)),
            resolver_scope: Arc::new(Mutex::new(resolver_scope)),
            auth_token: Arc::new(Mutex::new(auth_token)),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            job_statuses: Arc::new(RwLock::new(HashMap::new())),
            cancelled: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
            poll_queue: poll_queue.clone(),
        });

        // One dispatcher thread runs every status poll, so the number of
        // concurrent pollers no longer grows with the number of jobs.
        {
            let deps = PollerDeps {
                store: coordinator.store.clone(),
                client: coordinator.phash_transport.clone(),
                statuses: coordinator.job_statuses.clone(),
                cancelled: coordinator.cancelled.clone(),
                in_flight: coordinator.in_flight.clone(),
                generation: coordinator.generation.clone(),
            };
            let queue = poll_queue.clone();
            thread::Builder::new()
                .name("phash-poller".into())
                .spawn(move || poll_dispatcher_loop(deps, queue))
                .ok();
        }

        // Resume the observation of active jobs from storage on startup. The
        // budget stored with each job decides whether it may still be polled.
        let coord_clone = coordinator.clone();
        thread::Builder::new()
            .name("phash-resume".into())
            .spawn(move || {
                coord_clone.resume_stored_jobs();
            })
            .ok();

        coordinator
    }

    pub fn update_auth(&self, base_url: &str, token: Option<&str>) {
        let next_scope = make_resolver_scope(base_url, token);
        let scope_changed = self
            .resolver_scope
            .lock()
            .map(|scope| *scope != next_scope)
            .unwrap_or(true);
        if let Ok(mut url_lock) = self.resolver_base_url.lock() {
            *url_lock = base_url.to_string();
        }
        if let Ok(mut tok_lock) = self.auth_token.lock() {
            *tok_lock = token.map(str::to_string);
        }
        if let Ok(mut scope_lock) = self.resolver_scope.lock() {
            *scope_lock = next_scope;
        }
        if scope_changed {
            // Everything in flight belonged to the account (or server) that is
            // being replaced, including answers still on the way.
            self.next_generation();
            if let Ok(mut in_flight) = self.in_flight.lock() {
                in_flight.clear();
            }
            if let Ok(mut statuses) = self.job_statuses.write() {
                statuses.clear();
            }
        }
        if token.is_none() {
            // Cancel current polling on logout
            self.cancelled.store(true, Ordering::SeqCst);
            self.next_generation();
            if let Ok(mut in_flight) = self.in_flight.lock() {
                in_flight.clear();
            }
        } else {
            self.cancelled.store(false, Ordering::SeqCst);
        }
    }

    /// Invalidates every status answer that is still in flight: queued polls
    /// and running requests of the previous generation are dropped instead of
    /// published for the video (or account) the user has moved on to.
    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn get_status(&self, video_id: &str) -> Option<PhashUiStatus> {
        let scope = self.resolver_scope.lock().ok()?.clone();
        self.job_statuses
            .read()
            .ok()?
            .get(&status_key(&scope, video_id))
            .cloned()
    }

    fn set_status(&self, resolver_scope: &str, video_id: &str, status: PhashUiStatus) {
        if let Ok(mut map) = self.job_statuses.write() {
            map.insert(status_key(resolver_scope, video_id), status);
        }
    }

    pub(super) fn status_for(record: &StoredPhashJob) -> PhashUiStatus {
        match record.state.to_ascii_lowercase().as_str() {
            "submitting" => PhashUiStatus {
                message: "Sending task to Resolver".into(),
                terminal: false,
            },
            // The POST went out but no answer came back, so this client cannot
            // know whether the Resolver took the task. It must not send it
            // again: the Resolver owns the task from here.
            "unconfirmed" => PhashUiStatus {
                message: "Resolver did not confirm the task; it will not be re-sent".into(),
                terminal: false,
            },
            "queued" => PhashUiStatus {
                message: "Video matching queued on Resolver".into(),
                terminal: false,
            },
            "processing" => PhashUiStatus {
                message: "Resolver is processing video matching".into(),
                terminal: false,
            },
            s if is_success_state(s) => PhashUiStatus {
                message: "Video matching complete".into(),
                terminal: true,
            },
            "failed" | "cancelled" => {
                let err_detail = record
                    .error_code
                    .as_deref()
                    .map(|c| format!(" ({c})"))
                    .unwrap_or_default();
                PhashUiStatus {
                    message: format!("Video matching failed{err_detail}"),
                    terminal: true,
                }
            }
            other => PhashUiStatus {
                message: format!("Resolver task state: {other}"),
                terminal: false,
            },
        }
    }

    fn resume_stored_jobs(&self) {
        let scope = self
            .resolver_scope
            .lock()
            .map(|scope| scope.clone())
            .unwrap_or_default();
        if scope.is_empty() || scope.ends_with("|unauthenticated") {
            return;
        }
        let Ok(jobs) = self.store.get_phash_jobs_for_scope(&scope) else {
            return;
        };
        let now = now_ms();
        for record in jobs {
            self.set_status(&scope, &record.video_id, Self::status_for(&record));
            let Some(job_id) = record.job_id.as_deref() else {
                // A record without a job id was never accepted by the Resolver.
                // Re-sending it at startup would be an unrequested POST whose
                // previous outcome is unknown, so the record only reports its
                // state until the user opens the video again.
                continue;
            };
            if !is_active_state(&record.state) {
                continue;
            }
            if !may_observe(&record, now) {
                // Budget spent in an earlier run: end observation locally and
                // leave the record alone (no failure, no new generation).
                let end = PollBudget::resume(&record, now)
                    .exhausted(now)
                    .unwrap_or(BudgetEnd::PollCount);
                self.set_status(
                    &scope,
                    &record.video_id,
                    PhashUiStatus {
                        message: budget_end_message(end),
                        terminal: false,
                    },
                );
                continue;
            }
            self.resume_poll(&record, job_id);
        }
    }

    /// Resumes polling for a stored active job without spawning a thread.
    /// The flight key guards against a user action starting the same job
    /// concurrently.
    fn resume_poll(&self, record: &StoredPhashJob, job_id: &str) {
        let flight_key = status_key(&record.resolver_scope, &record.video_id);
        if let Ok(mut in_flight) = self.in_flight.lock() {
            if !in_flight.insert(flight_key) {
                return; // a job thread or poller already owns this video
            }
        }
        let resolver_url = self
            .resolver_base_url
            .lock()
            .map(|url| url.clone())
            .unwrap_or_default();
        let token = self
            .auth_token
            .lock()
            .ok()
            .and_then(|token| token.clone())
            .unwrap_or_default();
        let now = now_ms();
        let budget = PollBudget::resume(record, now);
        self.poll_queue.push(PendingPoll {
            video_id: record.video_id.clone(),
            job_id: job_id.to_string(),
            resolver_scope: record.resolver_scope.clone(),
            resolver_url,
            token,
            due: Instant::now() + budget.backoff(),
            budget,
            generation: self.current_generation(),
        });
    }

    pub fn enqueue_generation(&self, item: &TvItem, observed_duration_ms: Option<u64>) {
        let Some(video_id) = adult_hub_video_id(item) else {
            return;
        };
        // A new playback is the point where answers for the previous video stop
        // being interesting.
        self.next_generation();
        self.start(video_id, Some(item.clone()), observed_duration_ms, None);
    }

    fn start(
        &self,
        video_id: String,
        item: Option<TvItem>,
        observed_duration_ms: Option<u64>,
        duration_override_us: Option<u64>,
    ) {
        let resolver_scope = self
            .resolver_scope
            .lock()
            .map(|scope| scope.clone())
            .unwrap_or_default();
        let flight_key = status_key(&resolver_scope, &video_id);
        if let Ok(mut in_flight) = self.in_flight.lock() {
            if !in_flight.insert(flight_key.clone()) {
                return; // deduplicate
            }
        }

        let store = self.store.clone();
        let client = self.phash_transport.clone();
        let resolver_url = self
            .resolver_base_url
            .lock()
            .map(|url| url.clone())
            .unwrap_or_default();
        let auth_token = self.auth_token.lock().ok().and_then(|token| token.clone());
        let in_flight_mutex = self.in_flight.clone();
        let statuses_mutex = self.job_statuses.clone();
        let cancelled = self.cancelled.clone();
        let poll_queue = self.poll_queue.clone();
        let generation = self.current_generation();

        thread::Builder::new()
            .name(format!("phash-{video_id}"))
            .spawn(move || {
                let vid = video_id.clone();
                // The flight key is handed over to the poll task when one is
                // queued; only then does it outlive this thread.
                let poll_enqueued = std::cell::Cell::new(false);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    Self::process_job(
                        &vid,
                        item.as_ref(),
                        observed_duration_ms,
                        duration_override_us,
                        &resolver_scope,
                        &resolver_url,
                        auth_token.as_deref(),
                        generation,
                        &store,
                        client.as_ref(),
                        &statuses_mutex,
                        &cancelled,
                        &poll_queue,
                        &poll_enqueued,
                    );
                }));

                if let Err(_panic) = result {
                    GLOBAL_LOG.w("PlaybackPhash", "Job processor thread panicked");
                }

                if !poll_enqueued.get() {
                    if let Ok(mut in_flight) = in_flight_mutex.lock() {
                        in_flight.remove(&flight_key);
                    }
                }
            })
            .ok();
    }

    #[allow(clippy::too_many_arguments)]
    fn process_job(
        video_id: &str,
        item: Option<&TvItem>,
        observed_duration_ms: Option<u64>,
        duration_override_us: Option<u64>,
        resolver_scope: &str,
        resolver_url: &str,
        token: Option<&str>,
        generation: u64,
        store: &LocalStore,
        client: &dyn PhashTransport,
        statuses_mutex: &RwLock<HashMap<String, PhashUiStatus>>,
        cancelled: &AtomicBool,
        poll_queue: &PollQueue,
        poll_enqueued: &std::cell::Cell<bool>,
    ) {
        let job = PhashJobContext {
            video_id,
            resolver_scope,
            resolver_url,
            token,
            store,
            client,
            statuses: statuses_mutex,
            cancelled,
            poll_queue,
            poll_enqueued,
            generation,
        };

        let stored = store
            .get_phash_job(resolver_scope, video_id)
            .unwrap_or(None);

        if report_stored_job(&job, stored.as_ref()) {
            return;
        }

        let Some(inputs) = resolve_generation_inputs(
            &job,
            stored.as_ref(),
            item,
            observed_duration_ms,
            duration_override_us,
        ) else {
            return;
        };

        announce_generation(&job, inputs.duration_us);
        submit_generation_task(&job, &inputs);
    }

    /// Queues the first status poll for a job. The calling job thread already
    /// owns the in-flight key (inserted by `start`); ownership passes to the
    /// poll task, so the key is only released when the polling settles.
    pub(super) fn enqueue_poll(job: &PhashJobContext<'_>, job_id: &str) {
        job.poll_enqueued.set(true);
        let record = StoredPhashJob {
            resolver_scope: job.resolver_scope.to_string(),
            video_id: job.video_id.to_string(),
            job_id: Some(job_id.to_string()),
            state: "queued".into(),
            error_code: None,
            duration_us: None,
            updated_at: 0,
            poll_count: 0,
            observing_since_ms: 0,
        };
        let budget = PollBudget::resume(&record, now_ms());
        job.poll_queue.push(PendingPoll {
            video_id: job.video_id.to_string(),
            job_id: job_id.to_string(),
            resolver_scope: job.resolver_scope.to_string(),
            resolver_url: job.resolver_url.to_string(),
            token: job.token.unwrap_or_default().to_string(),
            due: Instant::now() + budget.backoff(),
            budget,
            generation: job.generation,
        });
    }

    /// Writes the poll counters back so a restart continues the same budget.
    fn persist_budget(task: &PendingPoll, deps: &PollerDeps) {
        let Ok(Some(mut record)) = deps
            .store
            .get_phash_job(&task.resolver_scope, &task.video_id)
        else {
            return;
        };
        record.poll_count = task.budget.polls();
        record.observing_since_ms = task.budget.observing_since_ms();
        let _ = deps.store.save_phash_job(&record);
    }

    fn publish(deps: &PollerDeps, task: &PendingPoll, message: impl Into<String>, terminal: bool) {
        if let Ok(mut map) = deps.statuses.write() {
            map.insert(
                status_key(&task.resolver_scope, &task.video_id),
                PhashUiStatus {
                    message: message.into(),
                    terminal,
                },
            );
        }
    }

    /// One status poll for one due task; `task.budget` is updated for the next
    /// reschedule. Every terminal path keeps the exact status text the former
    /// per-job poll loop published.
    fn poll_once(task: &mut PendingPoll, deps: &PollerDeps) -> PollOutcome {
        let resolver_scope = task.resolver_scope.as_str();
        let video_id = task.video_id.as_str();
        let job_id = task.job_id.as_str();

        if !is_current_generation(task.generation, deps.generation.load(Ordering::SeqCst)) {
            // The user switched video or account; this answer is not wanted.
            return PollOutcome::Done;
        }

        if deps.cancelled.load(Ordering::SeqCst) {
            return PollOutcome::Done;
        }

        if task.token.is_empty() || task.resolver_url.is_empty() {
            return PollOutcome::Done;
        }

        if let Some(end) = task.budget.exhausted(now_ms()) {
            // Local end of observation: the Resolver keeps the task, nothing is
            // marked failed and no generation is queued again.
            Self::publish(deps, task, budget_end_message(end), false);
            Self::persist_budget(task, deps);
            return PollOutcome::Done;
        }

        match deps
            .client
            .get_phash_job(&task.resolver_url, &task.token, job_id)
        {
            Ok(response) => {
                let Some(job) = response.job else {
                    Self::publish(
                        deps,
                        task,
                        "Resolver returned an invalid task status",
                        false,
                    );
                    return PollOutcome::Done;
                };

                if job.id != job_id || job.video_id != video_id {
                    Self::publish(
                        deps,
                        task,
                        "Resolver returned mismatched task status",
                        false,
                    );
                    return PollOutcome::Done;
                }

                if let Some(ref profile) = job.decoder_profile {
                    if !SUPPORTED_DECODER_PROFILES.contains(&profile.as_str()) {
                        Self::publish(
                            deps,
                            task,
                            "Resolver task uses an unsupported decoder profile",
                            false,
                        );
                        return PollOutcome::Done;
                    }
                }

                if !is_current_generation(task.generation, deps.generation.load(Ordering::SeqCst)) {
                    // The user moved on while the request was on the wire: drop
                    // the answer instead of writing it into the new session.
                    return PollOutcome::Done;
                }

                let state = job.state.to_ascii_lowercase();
                let mut record = StoredPhashJob {
                    resolver_scope: resolver_scope.to_string(),
                    video_id: video_id.to_string(),
                    job_id: Some(job_id.to_string()),
                    state: state.clone(),
                    error_code: job.error_code,
                    duration_us: None,
                    updated_at: 0,
                    poll_count: task.budget.polls(),
                    observing_since_ms: task.budget.observing_since_ms(),
                };

                if is_success_state(&state) {
                    record.state = "done".into();
                    let _ = deps.store.save_phash_job(&record);
                    Self::publish(deps, task, "Video matching complete", true);
                    PollOutcome::Done
                } else if state == "failed" || state == "cancelled" {
                    let _ = deps.store.save_phash_job(&record);
                    if let Ok(mut map) = deps.statuses.write() {
                        map.insert(
                            status_key(resolver_scope, video_id),
                            Self::status_for(&record),
                        );
                    }
                    PollOutcome::Done
                } else if is_active_state(&state) {
                    task.budget.record_active();
                    record.poll_count = task.budget.polls();
                    let _ = deps.store.save_phash_job(&record);
                    if let Ok(mut map) = deps.statuses.write() {
                        map.insert(
                            status_key(resolver_scope, video_id),
                            Self::status_for(&record),
                        );
                    }
                    PollOutcome::Reschedule
                } else {
                    task.budget.record_active();
                    record.poll_count = task.budget.polls();
                    let _ = deps.store.save_phash_job(&record);
                    Self::publish(deps, task, format!("Resolver task state: {state}"), false);
                    PollOutcome::Reschedule
                }
            }
            Err(ResolverError::Auth(code)) => {
                Self::publish(
                    deps,
                    task,
                    format!("Adult Hub authorization was rejected (HTTP {code}); sign in again"),
                    false,
                );
                PollOutcome::Done
            }
            Err(ResolverError::NotFound) => {
                let _ = deps.store.remove_phash_job(resolver_scope, video_id);
                Self::publish(deps, task, "Resolver task is no longer available", false);
                PollOutcome::Done
            }
            Err(e) => {
                if !e.is_retryable() {
                    Self::publish(
                        deps,
                        task,
                        format!("Could not check Resolver task ({e})"),
                        false,
                    );
                    return PollOutcome::Done;
                }
                GLOBAL_LOG.i(
                    "PlaybackPhash",
                    &format!("status request failed ({e}); retrying with backoff"),
                );
                task.budget.record_failure();
                Self::persist_budget(task, deps);
                Self::publish(
                    deps,
                    task,
                    "Resolver unavailable; retrying status check",
                    false,
                );
                PollOutcome::Reschedule
            }
        }
    }
}

/// Releases the in-flight key a finished poll task owned.
fn release_flight_key(deps: &PollerDeps, task: &PendingPoll) {
    if let Ok(mut in_flight) = deps.in_flight.lock() {
        in_flight.remove(&status_key(&task.resolver_scope, &task.video_id));
    }
}

/// The single dispatcher thread: one due task at a time, re-queuing the ones
/// that are still active.
fn poll_dispatcher_loop(deps: PollerDeps, queue: Arc<PollQueue>) {
    loop {
        let mut task = queue.next_due();
        if deps.cancelled.load(Ordering::SeqCst) {
            release_flight_key(&deps, &task);
            continue;
        }
        if !is_current_generation(task.generation, deps.generation.load(Ordering::SeqCst)) {
            // Queued for a video/account the user has left.
            release_flight_key(&deps, &task);
            continue;
        }
        match PhashCoordinator::poll_once(&mut task, &deps) {
            PollOutcome::Done => release_flight_key(&deps, &task),
            PollOutcome::Reschedule => {
                task.due = Instant::now() + task.budget.backoff();
                queue.push(task);
            }
        }
    }
}
