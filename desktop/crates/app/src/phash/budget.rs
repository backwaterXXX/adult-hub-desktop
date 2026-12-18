//! The observation budget of one pHash status job.
//!
//! The Resolver owns the job; this client only *observes* it. Observation is
//! therefore bounded: a fixed number of status polls, a lifetime, and an
//! exponential backoff between polls. When the budget is spent the client stops
//! observing locally — it never marks the Resolver's task as failed and never
//! queues the generation again.
//!
//! The counters live in `phash_jobs` so a restart continues the same budget
//! instead of resetting it (the pre-0.8.6 code restarted the poll count on every
//! launch, which is how one job could be polled for days).

use adult_hub_storage::StoredPhashJob;
use std::time::Duration;

/// Status polls one job may spend over its whole life, restarts included.
pub(super) const MAX_POLLS: usize = 720;
/// How long one job may be observed, restarts included (~1 hour).
pub(super) const OBSERVATION_BUDGET_MS: u64 = 60 * 60 * 1000;
/// First delay between two status polls.
pub(super) const BASE_BACKOFF: Duration = Duration::from_secs(5);
/// Ceiling for the exponential backoff.
pub(super) const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// Why observation stopped, for the status text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BudgetEnd {
    /// The poll count is spent.
    PollCount,
    /// The observation lifetime is spent.
    Lifetime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PollBudget {
    polls: usize,
    max_polls: usize,
    observing_since_ms: u64,
    budget_ms: u64,
    backoff: Duration,
}

impl PollBudget {
    /// Builds the budget for a job, continuing the counters a previous run left
    /// in the store. A record without a start time starts observing now.
    pub(super) fn resume(record: &StoredPhashJob, now_ms: u64) -> Self {
        Self {
            polls: record.poll_count,
            max_polls: MAX_POLLS,
            observing_since_ms: if record.observing_since_ms == 0 {
                now_ms
            } else {
                record.observing_since_ms
            },
            budget_ms: OBSERVATION_BUDGET_MS,
            backoff: BASE_BACKOFF,
        }
    }

    pub(super) fn polls(&self) -> usize {
        self.polls
    }

    pub(super) fn observing_since_ms(&self) -> u64 {
        self.observing_since_ms
    }

    /// `Some(reason)` once the budget is spent, so the caller can end the
    /// observation locally instead of polling again.
    pub(super) fn exhausted(&self, now_ms: u64) -> Option<BudgetEnd> {
        if self.polls >= self.max_polls {
            return Some(BudgetEnd::PollCount);
        }
        if now_ms.saturating_sub(self.observing_since_ms) >= self.budget_ms {
            return Some(BudgetEnd::Lifetime);
        }
        None
    }

    /// Counts one poll that reached the Resolver and kept the job active.
    pub(super) fn record_active(&mut self) {
        self.polls += 1;
        self.backoff = BASE_BACKOFF;
    }

    /// Counts one poll that failed transiently and grows the delay.
    pub(super) fn record_failure(&mut self) {
        self.polls += 1;
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
    }

    pub(super) fn backoff(&self) -> Duration {
        self.backoff
    }
}

/// Text shown when the client stops observing because its own budget ran out.
/// The Resolver keeps the task; nothing is reported as failed.
pub(super) fn budget_end_message(end: BudgetEnd) -> String {
    match end {
        BudgetEnd::PollCount | BudgetEnd::Lifetime => {
            "Stopped watching the Resolver task locally; the Resolver keeps processing it".into()
        }
    }
}

/// Whether a stored job still has budget left, so `resume_stored_jobs` neither
/// re-polls an exhausted record nor restarts a generation.
pub(super) fn may_observe(record: &StoredPhashJob, now_ms: u64) -> bool {
    if record.job_id.is_none() {
        return false;
    }
    PollBudget::resume(record, now_ms)
        .exhausted(now_ms)
        .is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(polls: usize, observing_since_ms: u64) -> StoredPhashJob {
        StoredPhashJob {
            resolver_scope: "scope".into(),
            video_id: "telegram:-1:2:3".into(),
            job_id: Some("job-1".into()),
            state: "queued".into(),
            error_code: None,
            duration_us: Some(1_000_000),
            updated_at: 0,
            poll_count: polls,
            observing_since_ms,
        }
    }

    #[test]
    fn a_fresh_record_starts_observing_now_and_is_not_exhausted() {
        let now = 1_700_000_000_000;
        let budget = PollBudget::resume(&record(0, 0), now);
        assert_eq!(budget.observing_since_ms(), now);
        assert_eq!(budget.exhausted(now), None);
        assert_eq!(budget.backoff(), BASE_BACKOFF);
    }

    #[test]
    fn poll_count_survives_a_restart_and_still_ends_observation() {
        // A restart is just a new resume of the same stored counters.
        let started = 1_700_000_000_000;
        let mut budget = PollBudget::resume(&record(0, started), started);
        for _ in 0..MAX_POLLS {
            assert_eq!(budget.exhausted(started + 1_000), None);
            budget.record_failure();
        }
        let after_restart = PollBudget::resume(&record(budget.polls(), started), started + 2_000);
        assert_eq!(after_restart.polls(), MAX_POLLS);
        assert_eq!(
            after_restart.exhausted(started + 2_000),
            Some(BudgetEnd::PollCount),
            "a restart must not reset the poll budget"
        );
    }

    #[test]
    fn lifetime_ends_observation_even_with_polls_left() {
        let started = 1_700_000_000_000;
        let now = started + OBSERVATION_BUDGET_MS;
        let budget = PollBudget::resume(&record(3, started), started);
        assert_eq!(budget.exhausted(now - 1), None);
        assert_eq!(budget.exhausted(now), Some(BudgetEnd::Lifetime));
    }

    #[test]
    fn backoff_doubles_on_failures_and_resets_on_an_active_answer() {
        let mut budget = PollBudget::resume(&record(0, 1), 1);
        budget.record_failure();
        assert_eq!(budget.backoff(), Duration::from_secs(10));
        budget.record_failure();
        assert_eq!(budget.backoff(), Duration::from_secs(20));
        for _ in 0..10 {
            budget.record_failure();
        }
        assert_eq!(budget.backoff(), MAX_BACKOFF, "backoff is capped");
        budget.record_active();
        assert_eq!(budget.backoff(), BASE_BACKOFF);
        assert_eq!(budget.polls(), 13, "every poll spends budget");
    }

    #[test]
    fn a_job_without_a_job_id_is_never_observed() {
        let mut no_job = record(0, 0);
        no_job.job_id = None;
        assert!(!may_observe(&no_job, 10));
        assert!(may_observe(&record(0, 0), 10));
        assert!(!may_observe(&record(MAX_POLLS, 0), 10));
    }
}
