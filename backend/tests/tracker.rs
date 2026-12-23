//! Task 8.3: the job tracker — SSE, polling fallbacks, timeout, leases, recovery.
//! Change add-handwritten-flag, task 4.2: the flag rides on the SSE status call.
#![allow(clippy::unwrap_used)]

mod support;

use std::{sync::Arc, time::Duration};

use fake_gateway::{Endpoint, FakeGateway, FakeGatewayConfig, ProgressReply, SseStep};
use ocr_backend::{
    app::AppState,
    audit::Actor,
    jobs::{
        repo::{self, EventSource, Job, JobStatus, NewJob, Owner},
        service::{self, Caller},
        tracker::{Tracker, TrackerSettings},
        validation::MediaType,
    },
};
use serde_json::json;
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn fast() -> TrackerSettings {
    TrackerSettings {
        lease: Duration::from_secs(1),
        renew_every: Duration::from_millis(200),
        sweep_every: Duration::from_millis(100),
        poll_interval: Duration::from_millis(50),
        max_tracking: Duration::from_secs(60),
        stale_submitting_after: Duration::from_secs(60),
        max_tracked: 64,
    }
}

struct Running {
    tracker: Arc<Tracker>,
    shutdown: CancellationToken,
    handle: JoinHandle<()>,
}

impl Running {
    fn start(state: &AppState, settings: TrackerSettings) -> Self {
        let tracker = Tracker::new(state.clone(), settings);
        let shutdown = CancellationToken::new();
        let handle = tracker.spawn(shutdown.clone());
        Self {
            tracker,
            shutdown,
            handle,
        }
    }

    /// Graceful stop: tasks end and leases are released.
    async fn stop(self) {
        self.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), self.handle)
            .await
            .unwrap()
            .unwrap();
    }

    /// A crash: everything stops at once and the leases stay held.
    async fn crash(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn setup(pool: &PgPool) -> (FakeGateway, AppState, Owner) {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let state = support::gateway_state(pool, &[], &fake.base_url(), fake.config());
    let owner = Owner::User(support::test_user(pool, "tracked").await);
    (fake, state, owner)
}

/// A job as the submit flow leaves it: `processing` with an upstream trace.
async fn uploaded_job(pool: &PgPool, owner: Owner, trace: &str) -> Uuid {
    uploaded_job_flagged(pool, owner, trace, false).await
}

async fn uploaded_job_flagged(pool: &PgPool, owner: Owner, trace: &str, handwritten: bool) -> Uuid {
    let id = repo::insert(
        pool,
        &NewJob {
            owner,
            filename: "a.pdf",
            media_type: MediaType::Pdf,
            size_bytes: 10,
            pages: 12,
            handwritten,
        },
    )
    .await
    .unwrap();
    assert!(repo::record_upload(pool, id, trace, Some("1"))
        .await
        .unwrap());
    id
}

async fn wait_until(pool: &PgPool, id: Uuid, done: impl Fn(&Job) -> bool) -> Job {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let job = repo::get(pool, id).await.unwrap().unwrap();
        if done(&job) {
            return job;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out; job is {:?} ({:?})",
            job.status,
            job.error_code
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_terminal(pool: &PgPool, id: Uuid) -> Job {
    wait_until(pool, id, |j| j.status.is_terminal()).await
}

fn calls_for(fake: &FakeGateway, endpoint: Endpoint, trace: &str) -> usize {
    fake.calls()
        .iter()
        .filter(|c| c.endpoint == Some(endpoint) && c.path.ends_with(trace))
        .count()
}

/// Upstream history after the submit flow's two system events.
async fn upstream_history(
    pool: &PgPool,
    id: Uuid,
) -> Vec<(EventSource, JobStatus, Option<String>)> {
    repo::events(pool, id)
        .await
        .unwrap()
        .into_iter()
        .skip(2)
        .map(|e| (e.source, e.status, e.upstream_status))
        .collect()
}

fn script_sse(fake: &FakeGateway, trace: &str, steps: &[SseStep]) {
    fake.script(|s| {
        s.sse.insert(trace.into(), steps.to_vec());
    });
}

fn script_progress(fake: &FakeGateway, trace: &str, replies: &[serde_json::Value]) {
    fake.script(|s| {
        s.progress.insert(
            trace.into(),
            replies.iter().cloned().map(ProgressReply::Json).collect(),
        );
    });
}

fn status(s: &str) -> SseStep {
    SseStep::Status(s.into())
}

/// Spec "Direct success path".
#[sqlx::test]
async fn success_over_sse(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(
        &fake,
        "T-OK",
        &[status("OCR_PROCESSING"), status("OCR_SUCCESS")],
    );
    let id = uploaded_job(&pool, owner, "T-OK").await;

    let tracker = Running::start(&state, fast());
    let job = wait_terminal(&pool, id).await;
    tracker.stop().await;

    assert_eq!(job.status, JobStatus::Completed);
    assert_eq!(
        upstream_history(&pool, id).await,
        [
            (
                EventSource::Sse,
                JobStatus::Processing,
                Some("OCR_PROCESSING".into())
            ),
            (
                EventSource::Sse,
                JobStatus::Completed,
                Some("OCR_SUCCESS".into())
            ),
        ]
    );
    assert_eq!(calls_for(&fake, Endpoint::SseStatus, "T-OK"), 1);
    assert_eq!(calls_for(&fake, Endpoint::Progress, "T-OK"), 0);
}

/// Spec "Queued path" and "Progress recorded".
#[sqlx::test]
async fn queued_switches_to_polling_until_success(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(&fake, "T-Q", &[status("PDF_PROCESSING"), status("QUEUED")]);
    script_progress(
        &fake,
        "T-Q",
        &[
            json!({"status": "OCR_QUEUED", "totalPages": 12, "processedPages": 5, "queuedPages": 7}),
            json!({"status": "OCR_SUCCESS", "totalPages": 12, "processedPages": 12}),
        ],
    );
    let id = uploaded_job(&pool, owner, "T-Q").await;

    let tracker = Running::start(&state, fast());
    let job = wait_terminal(&pool, id).await;
    tracker.stop().await;

    assert_eq!(job.status, JobStatus::Completed);
    let p = job.progress.unwrap();
    assert_eq!((p.processed_pages, p.total_pages), (Some(12), Some(12)));
    let events = repo::events(&pool, id).await.unwrap();
    let queued_progress = events
        .iter()
        .find(|e| e.source == EventSource::Progress && e.status == JobStatus::Queued)
        .expect("a queued progress event");
    let p = queued_progress.progress.as_ref().unwrap();
    assert_eq!((p.processed_pages, p.total_pages), (Some(5), Some(12)));
    assert_eq!(
        upstream_history(&pool, id).await,
        [
            (
                EventSource::Sse,
                JobStatus::Processing,
                Some("PDF_PROCESSING".into())
            ),
            (EventSource::Sse, JobStatus::Queued, Some("QUEUED".into())),
            (
                EventSource::Progress,
                JobStatus::Queued,
                Some("OCR_QUEUED".into())
            ),
            (
                EventSource::Progress,
                JobStatus::Completed,
                Some("OCR_SUCCESS".into())
            ),
        ]
    );
    // The upload's projectId goes back on every status call (doc V3.0).
    let queries: Vec<_> = fake
        .calls()
        .into_iter()
        .filter(|c| c.path.ends_with("T-Q"))
        .map(|c| c.query)
        .collect();
    assert!(queries.len() >= 3, "{queries:?}");
    assert!(
        queries.iter().all(|q| q.as_deref() == Some("projectId=1")),
        "{queries:?}"
    );
}

/// Spec "Stream drops early".
#[sqlx::test]
async fn stream_ending_without_a_final_status_falls_back_to_polling(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(&fake, "T-DROP", &[status("OCR_PROCESSING")]);
    let id = uploaded_job(&pool, owner, "T-DROP").await;

    let tracker = Running::start(&state, fast());
    let job = wait_terminal(&pool, id).await;
    tracker.stop().await;

    assert_eq!(job.status, JobStatus::Completed);
    assert_eq!(calls_for(&fake, Endpoint::SseStatus, "T-DROP"), 1);
    assert!(calls_for(&fake, Endpoint::Progress, "T-DROP") >= 1);
    let last = upstream_history(&pool, id).await.pop().unwrap();
    assert_eq!(last.0, EventSource::Progress);
}

#[sqlx::test]
async fn upstream_failure_fails_the_job(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(
        &fake,
        "T-FAIL",
        &[status("OCR_PROCESSING"), status("PDF_FAILED")],
    );
    let id = uploaded_job(&pool, owner, "T-FAIL").await;

    let tracker = Running::start(&state, fast());
    let job = wait_terminal(&pool, id).await;
    tracker.stop().await;

    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.error_code.as_deref(), Some("GATEWAY_OCR_FAILED"));
    assert_eq!(job.upstream_status.as_deref(), Some("PDF_FAILED"));
}

/// Spec "Tracking timeout".
#[sqlx::test]
async fn job_not_finished_in_time_fails_with_gateway_timeout(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(&fake, "T-SLOW", &[status("QUEUED")]);
    script_progress(&fake, "T-SLOW", &[json!({"status": "OCR_QUEUED"})]);
    let id = uploaded_job(&pool, owner, "T-SLOW").await;

    let settings = TrackerSettings {
        max_tracking: Duration::from_secs(1),
        ..fast()
    };
    let tracker = Running::start(&state, settings);
    let job = wait_terminal(&pool, id).await;
    tracker.stop().await;

    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.error_code.as_deref(), Some("GATEWAY_TIMEOUT"));
    assert!(
        calls_for(&fake, Endpoint::Progress, "T-SLOW") >= 2,
        "it kept polling until then"
    );
}

/// Spec "Restart during processing": a job whose previous lease holder is
/// gone resumes by progress polling, without reopening the stream.
#[sqlx::test]
async fn recovered_job_resumes_by_polling(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    let id = uploaded_job(&pool, owner, "T-REC").await;
    sqlx::query(
        "UPDATE jobs SET lease_owner = 'gone-0001', lease_expires_at = now() - interval '1 second'
          WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();

    let tracker = Running::start(&state, fast());
    let job = wait_terminal(&pool, id).await;
    tracker.stop().await;

    assert_eq!(job.status, JobStatus::Completed);
    assert_eq!(calls_for(&fake, Endpoint::SseStatus, "T-REC"), 0);
    assert!(calls_for(&fake, Endpoint::Progress, "T-REC") >= 1);
}

/// A live lease held by another instance is left alone.
#[sqlx::test]
async fn jobs_leased_elsewhere_are_not_touched(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    let id = uploaded_job(&pool, owner, "T-HELD").await;
    sqlx::query(
        "UPDATE jobs SET lease_owner = 'other-0001', lease_expires_at = now() + interval '1 hour'
          WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();

    let tracker = Running::start(&state, fast());
    tokio::time::sleep(Duration::from_millis(500)).await;
    tracker.stop().await;

    assert_eq!(
        repo::get(&pool, id).await.unwrap().unwrap().status,
        JobStatus::Processing
    );
    assert!(fake.calls().is_empty());
}

/// Lease takeover after a crash: B resumes the job A was following.
#[sqlx::test]
async fn crashed_instance_is_taken_over_after_its_lease_expires(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(
        &fake,
        "T-CRASH",
        &[
            status("OCR_PROCESSING"),
            SseStep::Wait(Duration::from_secs(30)),
            status("OCR_SUCCESS"),
        ],
    );
    let id = uploaded_job(&pool, owner, "T-CRASH").await;

    let a = Running::start(&state, fast());
    let a_name = a.tracker.instance().to_owned();
    wait_until(&pool, id, |j| {
        j.upstream_status.as_deref() == Some("OCR_PROCESSING")
    })
    .await;
    a.crash().await;

    let b = Running::start(&state, fast());
    let job = wait_terminal(&pool, id).await;
    let b_name = b.tracker.instance().to_owned();
    b.stop().await;

    assert_eq!(job.status, JobStatus::Completed);
    assert_ne!(a_name, b_name);
    let owner: String = sqlx::query_scalar("SELECT lease_owner FROM jobs WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(owner, b_name);
    assert_eq!(
        calls_for(&fake, Endpoint::SseStatus, "T-CRASH"),
        1,
        "only A opened the stream"
    );
    assert_eq!(
        upstream_history(&pool, id).await.last().unwrap().0,
        EventSource::Progress
    );
}

/// Two live instances: every job is followed by exactly one of them.
#[sqlx::test]
async fn two_instances_follow_each_job_once(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    let traces: Vec<String> = (0..8).map(|i| format!("T-PAIR-{i}")).collect();
    let mut ids = Vec::new();
    for trace in &traces {
        script_sse(
            &fake,
            trace,
            &[
                status("OCR_PROCESSING"),
                SseStep::Wait(Duration::from_millis(300)),
                status("OCR_SUCCESS"),
            ],
        );
        ids.push(uploaded_job(&pool, owner, trace).await);
    }

    let a = Running::start(&state, fast());
    let b = Running::start(&state, fast());
    for id in &ids {
        assert_eq!(wait_terminal(&pool, *id).await.status, JobStatus::Completed);
    }
    a.stop().await;
    b.stop().await;

    for trace in &traces {
        assert_eq!(calls_for(&fake, Endpoint::SseStatus, trace), 1, "{trace}");
        assert_eq!(calls_for(&fake, Endpoint::Progress, trace), 0, "{trace}");
    }
}

/// Graceful shutdown frees leases, so the next instance resumes immediately.
#[sqlx::test]
async fn graceful_stop_releases_leases(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(
        &fake,
        "T-STOP",
        &[
            status("OCR_PROCESSING"),
            SseStep::Wait(Duration::from_secs(30)),
        ],
    );
    let id = uploaded_job(&pool, owner, "T-STOP").await;
    let settings = TrackerSettings {
        lease: Duration::from_secs(3600),
        ..fast()
    };

    let a = Running::start(&state, settings.clone());
    wait_until(&pool, id, |j| {
        j.upstream_status.as_deref() == Some("OCR_PROCESSING")
    })
    .await;
    a.stop().await;
    let released: bool =
        sqlx::query_scalar("SELECT lease_expires_at IS NULL FROM jobs WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(released);

    // Despite the one-hour lease length, B does not wait for an expiry.
    let b = Running::start(&state, settings);
    assert_eq!(wait_terminal(&pool, id).await.status, JobStatus::Completed);
    b.stop().await;
    assert_eq!(calls_for(&fake, Endpoint::SseStatus, "T-STOP"), 1);
}

/// A crash mid-upload leaves a job in `submitting`; the sweep fails it.
#[sqlx::test]
async fn submissions_stranded_mid_upload_are_failed(pool: PgPool) {
    let (_fake, state, owner) = setup(&pool).await;
    let new = |name| NewJob {
        owner,
        filename: name,
        media_type: MediaType::Png,
        size_bytes: 1,
        pages: 1,
        handwritten: false,
    };
    let stranded = repo::insert(&pool, &new("old.png")).await.unwrap();
    let in_flight = repo::insert(&pool, &new("new.png")).await.unwrap();
    sqlx::query("UPDATE jobs SET created_at = now() - interval '10 minutes' WHERE id = $1")
        .bind(stranded)
        .execute(&pool)
        .await
        .unwrap();

    let tracker = Running::start(&state, fast());
    let job = wait_terminal(&pool, stranded).await;
    tracker.stop().await;

    assert_eq!(job.error_code.as_deref(), Some("GATEWAY_UPLOAD_UNCERTAIN"));
    assert_eq!(
        repo::get(&pool, in_flight).await.unwrap().unwrap().status,
        JobStatus::Submitting,
        "an upload still within its timeout is left alone"
    );
}

/// Change add-handwritten-flag, spec "Handwritten flag on the status stream":
/// a flagged job's SSE call carries `isHandWritten=true`, its progress polls
/// and result download do not, and an unflagged job's SSE call has no flag.
#[sqlx::test]
async fn handwritten_flag_rides_only_on_the_sse_status_call(pool: PgPool) {
    let (fake, state, owner) = setup(&pool).await;
    script_sse(&fake, "T-HW", &[status("PDF_PROCESSING"), status("QUEUED")]);
    script_progress(
        &fake,
        "T-HW",
        &[
            json!({"status": "OCR_QUEUED", "totalPages": 12, "processedPages": 5}),
            json!({"status": "OCR_SUCCESS", "totalPages": 12, "processedPages": 12}),
        ],
    );
    script_sse(
        &fake,
        "T-PR",
        &[status("OCR_PROCESSING"), status("OCR_SUCCESS")],
    );
    let flagged = uploaded_job_flagged(&pool, owner, "T-HW", true).await;
    let plain = uploaded_job(&pool, owner, "T-PR").await;

    let tracker = Running::start(&state, fast());
    assert_eq!(
        wait_terminal(&pool, flagged).await.status,
        JobStatus::Completed
    );
    assert_eq!(
        wait_terminal(&pool, plain).await.status,
        JobStatus::Completed
    );
    tracker.stop().await;

    let Owner::User(user_id) = owner else {
        unreachable!("setup makes a user")
    };
    let caller = Caller {
        owner,
        actor: Actor::User(user_id),
        source_ip: None,
    };
    let resp = service::download(&state, &caller, flagged, "txt")
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);

    let calls_to = |trace: &str| -> Vec<(Endpoint, Option<String>)> {
        fake.calls()
            .into_iter()
            .filter(|c| c.path.ends_with(trace))
            .map(|c| (c.endpoint.unwrap(), c.query))
            .collect()
    };
    let flagged_calls = calls_to("T-HW");
    let sse: Vec<_> = flagged_calls
        .iter()
        .filter(|(e, _)| *e == Endpoint::SseStatus)
        .collect();
    assert_eq!(
        sse,
        [&(
            Endpoint::SseStatus,
            Some("projectId=1&isHandWritten=true".into())
        )]
    );
    let others: Vec<_> = flagged_calls
        .iter()
        .filter(|(e, _)| *e != Endpoint::SseStatus)
        .collect();
    assert!(
        others.iter().any(|(e, _)| *e == Endpoint::Progress)
            && others.iter().any(|(e, _)| *e == Endpoint::Download),
        "{flagged_calls:?}"
    );
    for (endpoint, query) in others {
        let query = query.as_deref().unwrap_or_default();
        assert!(!query.contains("isHandWritten"), "{endpoint:?}: {query}");
    }
    assert_eq!(
        calls_to("T-PR"),
        [(Endpoint::SseStatus, Some("projectId=1".into()))]
    );
}
