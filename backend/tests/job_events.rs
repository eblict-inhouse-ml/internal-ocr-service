//! Task 8.4: NOTIFY fan-out and the per-job SSE stream.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use axum::{
    body::{Body, BodyDataStream},
    extract::{Path, State},
    http::{Request, StatusCode},
    routing::get,
    Router,
};
use chrono::Utc;
use futures::StreamExt as _;
use ocr_backend::{
    app::AppState,
    gateway::Progress,
    jobs::{
        events, fanout,
        repo::{self, EventSource, JobStatus, NewJob, Owner, Transition},
        validation::MediaType,
    },
};
use serde_json::Value;
use sqlx::{postgres::PgPoolOptions, PgPool};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use uuid::Uuid;

/// One app instance: its own state, pool, and `LISTEN` connection.
struct Instance {
    state: AppState,
    shutdown: CancellationToken,
}

impl Instance {
    async fn start(pool: PgPool) -> Self {
        let state = support::state(pool);
        let shutdown = CancellationToken::new();
        fanout::start_listener(
            state.db.clone(),
            state.job_updates.clone(),
            shutdown.clone(),
        )
        .await;
        Self { state, shutdown }
    }

    fn router(&self, owner: Owner, keep_alive: Duration) -> Router {
        Router::new()
            .route(
                "/jobs/{id}/events",
                get(
                    move |State(state): State<AppState>, Path(id): Path<Uuid>| async move {
                        events::stream_with(&state, owner, id, keep_alive).await
                    },
                ),
            )
            .layer(axum::middleware::from_fn(
                ocr_backend::http::middleware::normalize_errors,
            ))
            .with_state(self.state.clone())
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[derive(Debug)]
enum Frame {
    Data(Value),
    Comment(String),
}

/// Reads `text/event-stream` frames off a response body.
struct SseReader {
    body: BodyDataStream,
    buf: String,
}

impl SseReader {
    async fn open(router: &Router, id: Uuid) -> Self {
        let req = Request::get(format!("/jobs/{id}/events"))
            .body(Body::empty())
            .unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        Self {
            body: resp.into_body().into_data_stream(),
            buf: String::new(),
        }
    }

    /// The next frame, or `None` once the server closed the stream.
    async fn next(&mut self) -> Option<Frame> {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let frame: String = self.buf.drain(..end + 2).collect();
                let mut data = String::new();
                for line in frame.lines() {
                    if let Some(comment) = line.strip_prefix(':') {
                        return Some(Frame::Comment(comment.trim().to_owned()));
                    }
                    if let Some(d) = line.strip_prefix("data:") {
                        data.push_str(d.trim_start());
                    }
                }
                return Some(Frame::Data(serde_json::from_str(&data).unwrap()));
            }
            let chunk = tokio::time::timeout(Duration::from_secs(5), self.body.next())
                .await
                .expect("no SSE frame within 5 s")?;
            self.buf
                .push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        }
    }

    /// The next data event, skipping keep-alive comments.
    async fn data(&mut self) -> Option<Value> {
        loop {
            match self.next().await? {
                Frame::Data(v) => return Some(v),
                Frame::Comment(_) => {}
            }
        }
    }
}

const SLOW: Duration = Duration::from_secs(3600);

async fn processing_job(pool: &PgPool, owner: Owner) -> Uuid {
    processing_job_flagged(pool, owner, false).await
}

async fn processing_job_flagged(pool: &PgPool, owner: Owner, handwritten: bool) -> Uuid {
    let id = repo::insert(
        pool,
        &NewJob {
            owner,
            filename: "নথি.pdf",
            media_type: MediaType::Pdf,
            size_bytes: 100,
            pages: 12,
            handwritten,
        },
    )
    .await
    .unwrap();
    assert!(
        repo::record_upload(pool, id, &format!("TR-{}", id.simple()), Some("9"))
            .await
            .unwrap()
    );
    id
}

async fn apply(pool: &PgPool, id: Uuid, t: Transition) {
    assert!(repo::apply_transition(pool, id, &t).await.unwrap());
}

fn queued_with(processed: i64, total: i64) -> Transition {
    Transition::new(JobStatus::Queued, EventSource::Progress, Utc::now()).with_progress(Progress {
        processed_pages: Some(processed),
        total_pages: Some(total),
        ..Progress::default()
    })
}

fn completed() -> Transition {
    Transition::new(JobStatus::Completed, EventSource::Sse, Utc::now())
        .with_upstream_status("OCR_SUCCESS")
}

/// Spec "Subscribe mid-flight".
#[sqlx::test]
async fn subscriber_mid_flight_sees_each_change_then_the_stream_closes(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "alice").await);
    let instance = Instance::start(pool.clone()).await;
    let id = processing_job(&pool, owner).await;
    let mut sse = SseReader::open(&instance.router(owner, SLOW), id).await;

    let first = sse.data().await.unwrap();
    assert_eq!(first["status"], "processing");
    assert_eq!(first["id"], id.to_string());
    assert_eq!(first["pages"], 12);
    assert_eq!(first["filename"], "নথি.pdf");
    for hidden in [
        "traceId",
        "projectId",
        "upstreamTraceId",
        "upstreamStatus",
        "leaseOwner",
    ] {
        assert!(first.get(hidden).is_none(), "{hidden} must not be exposed");
    }

    apply(&pool, id, queued_with(4, 12)).await;
    let queued = sse.data().await.unwrap();
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["progress"]["processedPages"], 4);
    assert_eq!(queued["progress"]["totalPages"], 12);

    apply(&pool, id, completed()).await;
    let done = sse.data().await.unwrap();
    assert_eq!(done["status"], "completed");
    assert!(done["finishedAt"].is_string());
    assert!(
        sse.next().await.is_none(),
        "closed after the terminal state"
    );
}

/// Spec "Subscribe after completion".
#[sqlx::test]
async fn subscriber_after_completion_gets_one_event(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "bob").await);
    let instance = Instance::start(pool.clone()).await;
    let id = processing_job(&pool, owner).await;
    apply(&pool, id, completed()).await;

    let mut sse = SseReader::open(&instance.router(owner, SLOW), id).await;
    assert_eq!(sse.data().await.unwrap()["status"], "completed");
    assert!(sse.next().await.is_none());
}

#[sqlx::test]
async fn failed_job_event_carries_the_error(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "carol").await);
    let instance = Instance::start(pool.clone()).await;
    let id = processing_job(&pool, owner).await;
    let mut sse = SseReader::open(&instance.router(owner, SLOW), id).await;
    assert_eq!(sse.data().await.unwrap()["error"], Value::Null);

    let fail = Transition::failed(
        repo::JobError::new(ocr_backend::error::ErrorCode::GatewayOcrFailed),
        EventSource::Sse,
        Utc::now(),
    );
    apply(&pool, id, fail).await;
    let failed = sse.data().await.unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "GATEWAY_OCR_FAILED");
    assert!(sse.next().await.is_none());
}

/// An update committed through another instance (its own pool) reaches a
/// subscriber of this one via NOTIFY.
#[sqlx::test]
async fn update_through_a_second_instance_reaches_the_first(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "dave").await);
    let first = Instance::start(pool.clone()).await;
    let second_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let second = Instance::start(second_pool.clone()).await;
    let mut seen_by_second = second.state.job_updates.subscribe();

    let id = processing_job(&pool, owner).await;
    // Drain the notice from the job's own creation on the second instance.
    while let Ok(Ok(_)) =
        tokio::time::timeout(Duration::from_millis(200), seen_by_second.recv()).await
    {}
    let mut sse = SseReader::open(&first.router(owner, SLOW), id).await;
    assert_eq!(sse.data().await.unwrap()["status"], "processing");

    apply(&second_pool, id, queued_with(1, 12)).await;
    assert_eq!(sse.data().await.unwrap()["status"], "queued");
    let notice = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let got = seen_by_second.recv().await.unwrap();
            if got == id {
                return got;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(notice, id);

    apply(&second_pool, id, completed()).await;
    assert_eq!(sse.data().await.unwrap()["status"], "completed");
    assert!(sse.next().await.is_none());
}

#[sqlx::test]
async fn other_owners_and_unknown_jobs_get_404(pool: PgPool) {
    let alice = Owner::User(support::test_user(&pool, "alice").await);
    let mallory = Owner::User(support::test_user(&pool, "mallory").await);
    let instance = Instance::start(pool.clone()).await;
    let id = processing_job(&pool, alice).await;

    for (owner, job) in [(mallory, id), (alice, Uuid::now_v7())] {
        let req = Request::get(format!("/jobs/{job}/events"))
            .body(Body::empty())
            .unwrap();
        let resp = support::send(&instance.router(owner, SLOW), req).await;
        assert_eq!(resp.status, StatusCode::NOT_FOUND);
        assert_eq!(resp.json()["code"], "JOB_NOT_FOUND");
    }
}

#[sqlx::test]
async fn idle_stream_sends_keep_alive_comments(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "erin").await);
    let instance = Instance::start(pool.clone()).await;
    let id = processing_job(&pool, owner).await;
    let mut sse = SseReader::open(&instance.router(owner, Duration::from_millis(100)), id).await;
    assert!(matches!(sse.next().await, Some(Frame::Data(_))));
    match sse.next().await {
        Some(Frame::Comment(text)) => assert_eq!(text, "keep-alive"),
        other => panic!("expected a keep-alive comment, got {other:?}"),
    }
}

/// A change whose notice never arrives (listener reconnecting) still reaches
/// the subscriber through the periodic re-read.
#[sqlx::test]
async fn missed_notice_is_caught_by_the_periodic_reread(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "frank").await);
    let instance = Instance::start(pool.clone()).await;
    let id = processing_job(&pool, owner).await;
    let mut sse = SseReader::open(&instance.router(owner, Duration::from_millis(150)), id).await;
    assert_eq!(sse.data().await.unwrap()["status"], "processing");

    // Bypass the repository: no pg_notify is sent for this change.
    sqlx::query(
        "UPDATE jobs SET status = 'completed', finished_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(sse.data().await.unwrap()["status"], "completed");
    assert!(sse.next().await.is_none());
}

/// Change add-handwritten-flag, spec scenario "Status stream events carry the
/// flag": every event of a flagged job has `isHandWritten: true`.
#[sqlx::test]
async fn every_event_of_a_handwritten_job_carries_the_flag(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "hiro").await);
    let instance = Instance::start(pool.clone()).await;
    let id = processing_job_flagged(&pool, owner, true).await;
    let mut sse = SseReader::open(&instance.router(owner, SLOW), id).await;

    let mut seen = Vec::new();
    seen.push(sse.data().await.unwrap());
    apply(&pool, id, queued_with(4, 12)).await;
    seen.push(sse.data().await.unwrap());
    apply(&pool, id, completed()).await;
    seen.push(sse.data().await.unwrap());
    assert!(sse.next().await.is_none());

    let statuses: Vec<_> = seen.iter().map(|e| e["status"].clone()).collect();
    assert_eq!(statuses, ["processing", "queued", "completed"]);
    for event in &seen {
        assert_eq!(event["isHandWritten"], true, "{event}");
    }
}
