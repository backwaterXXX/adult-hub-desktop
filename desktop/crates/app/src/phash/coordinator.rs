//! The coordinator that owns job state and drives one job end to end.

use super::PhashUiStatus;
use super::ids::adult_hub_video_id;
use super::inputs::resolve_generation_inputs;
use super::jobs::{
    PhashJobContext, SUPPORTED_DECODER_PROFILES, announce_generation, report_stored_job,
    submit_generation_task,
};
use super::status::{is_active_state, is_success_state, make_resolver_scope, status_key};
use crate::diagnostics::GLOBAL_LOG;
use adult_hub_client::{ResolverClient, ResolverError, TvItem};
use adult_hub_storage::{LocalStore, StoredPhashJob};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

pub struct PhashCoordinator {
    store: Arc<LocalStore>,
    resolver_client: Arc<ResolverClient>,
    resolver_base_url: Arc<Mutex<String>>,
    resolver_scope: Arc<Mutex<String>>,
    auth_token: Arc<Mutex<Option<String>>>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    job_statuses: Arc<RwLock<HashMap<String, PhashUiStatus>>>,
    cancelled: Arc<AtomicBool>,
}

impl PhashCoordinator {
    pub fn new(
        store: Arc<LocalStore>,
        resolver_client: Arc<ResolverClient>,
        resolver_base_url: String,
        auth_token: Option<String>,
    ) -> Arc<Self> {
        let resolver_scope = make_resolver_scope(&resolver_base_url, auth_token.as_deref());
        let coordinator = Arc::new(Self {
            store,
            resolver_client,
            resolver_base_url: Arc::new(Mutex::new(resolver_base_url)),
            resolver_scope: Arc::new(Mutex::new(resolver_scope)),
            auth_token: Arc::new(Mutex::new(auth_token)),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            job_statuses: Arc::new(RwLock::new(HashMap::new())),
            cancelled: Arc::new(AtomicBool::new(false)),
        });

        // Resume active or submitting jobs from storage on startup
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
            if let Ok(mut in_flight) = self.in_flight.lock() {
                in_flight.clear();
            }
        } else {
            self.cancelled.store(false, Ordering::SeqCst);
        }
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
        if let Ok(jobs) = self.store.get_phash_jobs_for_scope(&scope) {
            for record in jobs {
                self.set_status(&scope, &record.video_id, Self::status_for(&record));
                if (record.job_id.is_some() && is_active_state(&record.state))
                    || (record.state == "submitting" && record.duration_us.is_some())
                {
                    self.start(record.video_id, None, None, record.duration_us);
                }
            }
        }
    }

    pub fn enqueue_generation(&self, item: &TvItem, observed_duration_ms: Option<u64>) {
        let Some(video_id) = adult_hub_video_id(item) else {
            return;
        };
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
        let client = self.resolver_client.clone();
        let resolver_url = self
            .resolver_base_url
            .lock()
            .map(|url| url.clone())
            .unwrap_or_default();
        let auth_token = self.auth_token.lock().ok().and_then(|token| token.clone());
        let in_flight_mutex = self.in_flight.clone();
        let statuses_mutex = self.job_statuses.clone();
        let cancelled = self.cancelled.clone();

        thread::Builder::new()
            .name(format!("phash-{}", video_id))
            .spawn(move || {
                let vid = video_id.clone();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    Self::process_job(
                        &vid,
                        item.as_ref(),
                        observed_duration_ms,
                        duration_override_us,
                        &resolver_scope,
                        &resolver_url,
                        auth_token.as_deref(),
                        &store,
                        &client,
                        &statuses_mutex,
                        &cancelled,
                    );
                }));

                if let Err(_panic) = result {
                    GLOBAL_LOG.w("PlaybackPhash", "Job processor thread panicked");
                }

                if let Ok(mut in_flight) = in_flight_mutex.lock() {
                    in_flight.remove(&flight_key);
                }
            })
            .ok();
    }

    fn process_job(
        video_id: &str,
        item: Option<&TvItem>,
        observed_duration_ms: Option<u64>,
        duration_override_us: Option<u64>,
        resolver_scope: &str,
        resolver_url: &str,
        token: Option<&str>,
        store: &LocalStore,
        client: &ResolverClient,
        statuses_mutex: &RwLock<HashMap<String, PhashUiStatus>>,
        cancelled: &AtomicBool,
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

    pub(super) fn poll_status(
        video_id: &str,
        job_id: &str,
        resolver_scope: &str,
        resolver_url: &str,
        token: &str,
        store: &LocalStore,
        client: &ResolverClient,
        statuses_mutex: &RwLock<HashMap<String, PhashUiStatus>>,
        cancelled: &AtomicBool,
    ) {
        let mut backoff = Duration::from_secs(5);
        let max_backoff = Duration::from_secs(60);
        let mut poll_count = 0usize;
        const MAX_POLLS: usize = 720; // ~1 hour maximum polling

        loop {
            if cancelled.load(Ordering::SeqCst) {
                return;
            }

            poll_count += 1;
            if poll_count > MAX_POLLS {
                if let Ok(mut map) = statuses_mutex.write() {
                    map.insert(
                        status_key(resolver_scope, video_id),
                        PhashUiStatus {
                            message: "Resolver task timed out after 1 hour".into(),
                            terminal: true,
                        },
                    );
                }
                return;
            }

            thread::sleep(backoff);

            if cancelled.load(Ordering::SeqCst) {
                return;
            }

            if token.is_empty() || resolver_url.is_empty() {
                return;
            }

            match client.get_phash_job(resolver_url, token, job_id) {
                Ok(response) => {
                    let Some(job) = response.job else {
                        if let Ok(mut map) = statuses_mutex.write() {
                            map.insert(
                                status_key(resolver_scope, video_id),
                                PhashUiStatus {
                                    message: "Resolver returned an invalid task status".into(),
                                    terminal: false,
                                },
                            );
                        }
                        return;
                    };

                    if job.id != job_id || job.video_id != video_id {
                        if let Ok(mut map) = statuses_mutex.write() {
                            map.insert(
                                status_key(resolver_scope, video_id),
                                PhashUiStatus {
                                    message: "Resolver returned mismatched task status".into(),
                                    terminal: false,
                                },
                            );
                        }
                        return;
                    }

                    if let Some(ref profile) = job.decoder_profile {
                        if !SUPPORTED_DECODER_PROFILES.contains(&profile.as_str()) {
                            if let Ok(mut map) = statuses_mutex.write() {
                                map.insert(
                                    status_key(resolver_scope, video_id),
                                    PhashUiStatus {
                                        message:
                                            "Resolver task uses an unsupported decoder profile"
                                                .into(),
                                        terminal: false,
                                    },
                                );
                            }
                            return;
                        }
                    }

                    let state = job.state.to_ascii_lowercase();
                    let record = StoredPhashJob {
                        resolver_scope: resolver_scope.to_string(),
                        video_id: video_id.to_string(),
                        job_id: Some(job_id.to_string()),
                        state: state.clone(),
                        error_code: job.error_code,
                        duration_us: None,
                        updated_at: 0,
                    };
                    let _ = store.save_phash_job(&record);

                    if is_success_state(&state) {
                        let _ = store.save_phash_job(&StoredPhashJob {
                            state: "done".into(),
                            ..record
                        });
                        if let Ok(mut map) = statuses_mutex.write() {
                            map.insert(
                                status_key(resolver_scope, video_id),
                                PhashUiStatus {
                                    message: "Video matching complete".into(),
                                    terminal: true,
                                },
                            );
                        }
                        return;
                    } else if state == "failed" || state == "cancelled" {
                        if let Ok(mut map) = statuses_mutex.write() {
                            map.insert(
                                status_key(resolver_scope, video_id),
                                Self::status_for(&record),
                            );
                        }
                        return;
                    } else if is_active_state(&state) {
                        if let Ok(mut map) = statuses_mutex.write() {
                            map.insert(
                                status_key(resolver_scope, video_id),
                                Self::status_for(&record),
                            );
                        }
                        backoff = Duration::from_secs(5); // reset backoff
                    } else {
                        if let Ok(mut map) = statuses_mutex.write() {
                            map.insert(
                                status_key(resolver_scope, video_id),
                                PhashUiStatus {
                                    message: format!("Resolver task state: {state}"),
                                    terminal: false,
                                },
                            );
                        }
                        backoff = Duration::from_secs(5);
                    }
                }
                Err(ResolverError::Auth(code)) => {
                    if let Ok(mut map) = statuses_mutex.write() {
                        map.insert(
                                status_key(resolver_scope, video_id),
                            PhashUiStatus {
                                message: format!(
                                    "Adult Hub authorization was rejected (HTTP {code}); sign in again"
                                ),
                                terminal: false,
                            },
                        );
                    }
                    return;
                }
                Err(ResolverError::NotFound) => {
                    let _ = store.remove_phash_job(resolver_scope, video_id);
                    if let Ok(mut map) = statuses_mutex.write() {
                        map.insert(
                            status_key(resolver_scope, video_id),
                            PhashUiStatus {
                                message: "Resolver task is no longer available".into(),
                                terminal: false,
                            },
                        );
                    }
                    return;
                }
                Err(e) => {
                    if !e.is_retryable() {
                        if let Ok(mut map) = statuses_mutex.write() {
                            map.insert(
                                status_key(resolver_scope, video_id),
                                PhashUiStatus {
                                    message: format!("Could not check Resolver task ({e})"),
                                    terminal: false,
                                },
                            );
                        }
                        return;
                    }
                    GLOBAL_LOG.i(
                        "PlaybackPhash",
                        &format!("status request failed ({e}); retrying with backoff"),
                    );
                    if let Ok(mut map) = statuses_mutex.write() {
                        map.insert(
                            status_key(resolver_scope, video_id),
                            PhashUiStatus {
                                message: "Resolver unavailable; retrying status check".into(),
                                terminal: false,
                            },
                        );
                    }
                    backoff = (backoff * 2).min(max_backoff);
                }
            }
        }
    }
}
