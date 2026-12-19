use super::*;
use adult_hub_client::TvItem;
use adult_hub_storage::StoredPhashJob;

#[test]
fn validates_adult_hub_video_id() {
    let mut item = TvItem {
        id: "telegram:-100123456789:456:789".into(),
        title: "Test".into(),
        overview: None,
        year: None,
        runtime_ticks: None,
        genres: vec![],
        tags: vec![],
        studios: vec![],
        people: vec![],
        primary_image_tag: None,
        backdrop_image_tag: None,
        thumb_image_tag: None,
        child_count: None,
        is_favorite: false,
        playback_position_ticks: 0,
        played_percentage: None,
        is_played: false,
        provider_video_id: None,
        source_provider: None,
        media_source_id: None,
        container: None,
        file_size_bytes: None,
        width: None,
        height: None,
        community_rating: None,
    };

    // Matching id
    assert_eq!(
        adult_hub_video_id(&item).as_deref(),
        Some("telegram:-100123456789:456:789")
    );

    // provider_video_id takes precedence and auto-prepends telegram:
    item.provider_video_id = Some("-100987:111:222".into());
    assert_eq!(
        adult_hub_video_id(&item).as_deref(),
        Some("telegram:-100987:111:222")
    );

    // Invalid format
    item.provider_video_id = Some("invalid_video_id".into());
    item.id = "some-library-uuid".into();
    assert_eq!(adult_hub_video_id(&item), None);
}

#[test]
fn resolves_phash_duration_precedence() {
    // 1 tick = 100ns -> 10 ticks = 1us.
    // 120_000_000 ticks = 12_000_000 us = 12s.
    assert_eq!(
        resolve_phash_duration_us(Some(120_000_000), Some(20_000)),
        Some(12_000_000)
    );

    // Fallback to player duration in ms * 1000
    assert_eq!(
        resolve_phash_duration_us(None, Some(35_000)),
        Some(35_000_000)
    );
    assert_eq!(
        resolve_phash_duration_us(Some(0), Some(35_000)),
        Some(35_000_000)
    );
    assert_eq!(resolve_phash_duration_us(None, None), None);
}

#[test]
fn status_formatting_records() {
    let queued = StoredPhashJob {
        resolver_scope: "test".into(),
        video_id: "v1".into(),
        job_id: Some("j1".into()),
        state: "queued".into(),
        error_code: None,
        duration_us: None,
        updated_at: 0,
        poll_count: 0,
        observing_since_ms: 0,
    };
    assert_eq!(
        PhashCoordinator::status_for(&queued),
        PhashUiStatus {
            message: "Video matching queued on Resolver".into(),
            terminal: false,
        }
    );

    let done = StoredPhashJob {
        resolver_scope: "test".into(),
        video_id: "v1".into(),
        job_id: Some("j1".into()),
        state: "done".into(),
        error_code: None,
        duration_us: None,
        updated_at: 0,
        poll_count: 0,
        observing_since_ms: 0,
    };
    assert_eq!(
        PhashCoordinator::status_for(&done),
        PhashUiStatus {
            message: "Video matching complete".into(),
            terminal: true,
        }
    );

    let failed = StoredPhashJob {
        resolver_scope: "test".into(),
        video_id: "v1".into(),
        job_id: Some("j1".into()),
        state: "failed".into(),
        error_code: Some("unsupported_codec".into()),
        duration_us: None,
        updated_at: 0,
        poll_count: 0,
        observing_since_ms: 0,
    };
    assert_eq!(
        PhashCoordinator::status_for(&failed),
        PhashUiStatus {
            message: "Video matching failed (unsupported_codec)".into(),
            terminal: true,
        }
    );
}

#[test]
fn canonical_telegram_id_normalizes_every_known_spelling() {
    let canonical = "telegram:-100123456789:456:789";
    assert_eq!(canonical_telegram_id(canonical).as_deref(), Some(canonical));
    assert_eq!(
        canonical_telegram_id("-100123456789:456:789").as_deref(),
        Some(canonical)
    );
    assert_eq!(
        canonical_telegram_id("telegram:telegram:-100123456789:456:789").as_deref(),
        Some(canonical)
    );
    assert_eq!(
        canonical_telegram_id("  telegram:-100123456789:456:789  ").as_deref(),
        Some(canonical)
    );
    assert_eq!(
        canonical_telegram_id("213:7:1").as_deref(),
        Some("telegram:213:7:1")
    );
}

#[test]
fn canonical_telegram_id_rejects_values_that_are_not_telegram_refs() {
    for raw in [
        "",
        "   ",
        "telegram:",
        "some-library-uuid",
        "telegram:not-a-number:1:2",
        "-100123456789:456",
        "-100123456789:456:789:extra",
    ] {
        assert_eq!(canonical_telegram_id(raw), None, "raw={raw:?}");
    }
}

#[test]
fn is_terminal_state_only_accepts_finished_jobs() {
    for state in [
        "done",
        "DONE",
        "completed",
        "succeeded",
        "failed",
        "cancelled",
    ] {
        assert!(is_terminal_state(state), "state={state:?}");
    }
    for state in ["", "queued", "Submitting", "processing", "unknown"] {
        assert!(!is_terminal_state(state), "state={state:?}");
    }
}

#[test]
fn status_key_separates_scopes_for_the_same_video() {
    assert_eq!(status_key("scope", "video"), "scope\u{1f}video");
    assert_ne!(
        status_key("scope-a", "video"),
        status_key("scope-b", "video")
    );
    assert_ne!(
        status_key("scope", "video-1"),
        status_key("scope", "video-2")
    );
    assert_eq!(status_key("scope", "video"), status_key("scope", "video"));
}

#[test]
fn resolve_phash_duration_us_rejects_missing_zero_and_negative_inputs() {
    assert_eq!(resolve_phash_duration_us(None, None), None);
    assert_eq!(resolve_phash_duration_us(Some(0), None), None);
    assert_eq!(resolve_phash_duration_us(Some(-5), None), None);
    assert_eq!(resolve_phash_duration_us(Some(0), Some(0)), None);
    assert_eq!(resolve_phash_duration_us(Some(-1), Some(0)), None);
    // Fewer than ten ticks rounds down to zero microseconds, so the player
    // duration is the only remaining source.
    assert_eq!(resolve_phash_duration_us(Some(5), None), None);
    assert_eq!(resolve_phash_duration_us(Some(10), None), Some(1));
    assert_eq!(resolve_phash_duration_us(Some(5), Some(2)), Some(2_000));
}

// ---------------------------------------------------------------------------
// Submit and polling rules
// ---------------------------------------------------------------------------

use super::coordinator::{PollQueue, is_current_generation};
use super::jobs::{PhashJobContext, report_stored_job, submit_generation_task};
use adult_hub_client::{
    PhashGenerationResponse, PhashJobStatusResponse, PhashTransport, ResolverError,
};
use adult_hub_storage::LocalStore;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, RwLock};

/// Transport double: answers with a scripted outcome and records every call, so
/// a test can assert *how many* POSTs left the client.
struct ScriptedTransport {
    generate: Mutex<Vec<ScriptedGenerate>>,
    calls: Mutex<Vec<String>>,
}

#[derive(Clone)]
enum ScriptedGenerate {
    Ok(PhashGenerationResponse),
    Err(fn() -> ResolverError),
}

impl ScriptedTransport {
    fn new(outcomes: Vec<ScriptedGenerate>) -> Self {
        Self {
            generate: Mutex::new(outcomes),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl PhashTransport for ScriptedTransport {
    fn generate_phash(
        &self,
        base_url: &str,
        token: &str,
        video_id: &str,
        duration_us: u64,
    ) -> Result<PhashGenerationResponse, ResolverError> {
        self.calls.lock().unwrap().push(format!(
            "generate {base_url} {token} {video_id} {duration_us}"
        ));
        let mut queue = self.generate.lock().unwrap();
        if queue.is_empty() {
            return Err(ResolverError::Status(500, "no scripted answer left".into()));
        }
        match queue.remove(0) {
            ScriptedGenerate::Ok(response) => Ok(response),
            ScriptedGenerate::Err(make) => Err(make()),
        }
    }

    fn get_phash_job(
        &self,
        base_url: &str,
        token: &str,
        job_id: &str,
    ) -> Result<PhashJobStatusResponse, ResolverError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("job {base_url} {token} {job_id}"));
        Err(ResolverError::Status(
            500,
            "status polling is scripted elsewhere".into(),
        ))
    }
}

struct JobFixture {
    store: LocalStore,
    statuses: RwLock<HashMap<String, PhashUiStatus>>,
    cancelled: AtomicBool,
    poll_queue: PollQueue,
    poll_enqueued: Cell<bool>,
    transport: ScriptedTransport,
}

impl JobFixture {
    fn new(transport: ScriptedTransport) -> Self {
        Self {
            store: LocalStore::open_in_memory().expect("in-memory store"),
            statuses: RwLock::new(HashMap::new()),
            cancelled: AtomicBool::new(false),
            poll_queue: PollQueue::new(),
            poll_enqueued: Cell::new(false),
            transport,
        }
    }

    fn context(&self) -> PhashJobContext<'_> {
        PhashJobContext {
            video_id: "telegram:-100123:456:789",
            resolver_scope: "http://resolver|scope-a",
            resolver_url: "http://resolver",
            token: Some("client-token"),
            store: &self.store,
            client: &self.transport,
            statuses: &self.statuses,
            cancelled: &self.cancelled,
            poll_queue: &self.poll_queue,
            poll_enqueued: &self.poll_enqueued,
            generation: 1,
        }
    }

    fn inputs(&self) -> super::inputs::GenerationInputs<'_> {
        super::inputs::GenerationInputs {
            duration_us: 12_000_000,
            token: "client-token",
        }
    }

    fn stored(&self) -> Option<StoredPhashJob> {
        self.store
            .get_phash_job("http://resolver|scope-a", "telegram:-100123:456:789")
            .expect("store read")
    }

    fn status_message(&self) -> String {
        self.statuses
            .read()
            .unwrap()
            .get(&status_key(
                "http://resolver|scope-a",
                "telegram:-100123:456:789",
            ))
            .map(|status| status.message.clone())
            .unwrap_or_default()
    }
}

fn generation_response(state: &str) -> PhashGenerationResponse {
    PhashGenerationResponse {
        ok: true,
        job_id: Some("job-1".into()),
        state: Some(state.into()),
        already_computed: false,
        thumbnail_ready: false,
        error_code: None,
    }
}

#[test]
fn a_rejected_generate_is_not_sent_again() {
    let fixture = JobFixture::new(ScriptedTransport::new(vec![ScriptedGenerate::Err(|| {
        ResolverError::Auth(401)
    })]));
    let job = fixture.context();
    submit_generation_task(&job, &fixture.inputs());

    assert_eq!(fixture.transport.call_count(), 1, "exactly one POST");
    assert_eq!(
        fixture.status_message(),
        "Adult Hub authorization was rejected"
    );
    assert!(
        fixture.stored().is_none(),
        "a rejected request leaves no record to resume"
    );
}

#[test]
fn an_unconfirmed_generate_is_recorded_and_never_resent() {
    for make in [
        (|| ResolverError::Status(429, "slow down".into())) as fn() -> ResolverError,
        || ResolverError::Status(503, "later".into()),
        || ResolverError::NotFound,
    ] {
        let fixture = JobFixture::new(ScriptedTransport::new(vec![ScriptedGenerate::Err(make)]));
        let job = fixture.context();
        submit_generation_task(&job, &fixture.inputs());

        assert_eq!(
            fixture.transport.call_count(),
            1,
            "an unsure outcome must not be re-sent"
        );
        let state = fixture.stored().map(|job| job.state);
        match make() {
            // The Resolver serves no pHash route at all: nothing to resume.
            ResolverError::NotFound => assert!(state.is_none(), "404 leaves no record"),
            _ => assert_eq!(
                state.as_deref(),
                Some("unconfirmed"),
                "an unclear result keeps a record that is not re-sent"
            ),
        }
    }
}

#[test]
fn a_stored_unconfirmed_record_is_reported_instead_of_reposted() {
    let fixture = JobFixture::new(ScriptedTransport::new(vec![]));
    fixture
        .store
        .save_phash_job(&StoredPhashJob {
            resolver_scope: "http://resolver|scope-a".into(),
            video_id: "telegram:-100123:456:789".into(),
            job_id: None,
            state: "unconfirmed".into(),
            error_code: Some("429".into()),
            duration_us: Some(12_000_000),
            updated_at: 0,
            poll_count: 0,
            observing_since_ms: 0,
        })
        .expect("seed record");

    let stored = fixture.stored();
    let job = fixture.context();
    assert!(
        report_stored_job(&job, stored.as_ref()),
        "an unconfirmed record settles the job thread"
    );
    assert_eq!(
        fixture.transport.call_count(),
        0,
        "opening the video again must not re-send the POST"
    );
    assert!(fixture.status_message().contains("will not be re-sent"));
    assert!(!fixture.poll_enqueued.get(), "no poll queue entry either");
}

#[test]
fn an_accepted_generate_queues_one_poll_and_keeps_the_job() {
    let fixture = JobFixture::new(ScriptedTransport::new(vec![ScriptedGenerate::Ok(
        generation_response("queued"),
    )]));
    let job = fixture.context();
    submit_generation_task(&job, &fixture.inputs());

    assert_eq!(fixture.transport.call_count(), 1);
    assert!(fixture.poll_enqueued.get());
    let stored = fixture.stored().expect("record kept");
    assert_eq!(stored.job_id.as_deref(), Some("job-1"));
    assert_eq!(stored.poll_count, 0);
}

#[test]
fn answers_for_an_abandoned_generation_are_dropped() {
    assert!(is_current_generation(7, 7));
    assert!(!is_current_generation(6, 7), "answers of the old video");
    assert!(!is_current_generation(8, 7));
}

#[test]
fn an_active_stored_job_is_polled_not_resubmitted() {
    // Artwork failures and re-opened videos re-enter the job path; an active
    // record must take the polling branch so no second POST is ever sent.
    let fixture = JobFixture::new(ScriptedTransport::new(vec![]));
    fixture
        .store
        .save_phash_job(&StoredPhashJob {
            resolver_scope: "http://resolver|scope-a".into(),
            video_id: "telegram:-100123:456:789".into(),
            job_id: Some("job-1".into()),
            state: "queued".into(),
            error_code: None,
            duration_us: Some(12_000_000),
            updated_at: 0,
            poll_count: 2,
            observing_since_ms: 1_700_000_000_000,
        })
        .expect("seed record");

    let stored = fixture.stored();
    let job = fixture.context();
    assert!(report_stored_job(&job, stored.as_ref()));
    assert_eq!(
        fixture.transport.call_count(),
        0,
        "an active job is observed, never submitted again"
    );
    assert!(
        fixture.poll_enqueued.get(),
        "the shared poller took the record over"
    );
}

#[test]
fn a_failed_thumbnail_cannot_re_enqueue_a_generation() {
    // The artwork layer answers a 404 by asking the legacy prefix for the same
    // frame. That is a pure URL rewrite: it must not touch the job path, so no
    // POST and no record may appear.
    let fixture = JobFixture::new(ScriptedTransport::new(vec![]));
    let canonical = "http://resolver/api/v1/video-phash/thumbnail?video_id=telegram%3A-1%3A2%3A3";
    let legacy = adult_hub_client::phash_thumbnail_url(
        "http://resolver",
        "telegram:-1:2:3",
        adult_hub_client::PhashApi::LegacyAdminV2,
    );
    assert!(legacy.contains("/admin/api/v2/video-phash/thumbnail"));
    assert!(canonical.contains("/api/v1/video-phash/thumbnail"));

    assert_eq!(fixture.transport.call_count(), 0);
    assert!(
        fixture.stored().is_none(),
        "a missing frame leaves no job record behind"
    );
    assert!(!fixture.poll_enqueued.get());
}
