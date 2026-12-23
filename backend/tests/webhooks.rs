//! Tasks 12.1–12.3: the webhook receiver and event processor.
#![allow(clippy::unwrap_used)]

mod support;

use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use chrono::{Duration, Utc};
use fake_gateway::{FakeGateway, FakeGatewayConfig};
use ocr_backend::{
    app::AppState,
    http,
    jobs::{
        repo::{self, JobStatus, NewJob, Owner},
        validation::MediaType,
    },
    webhooks::{processor, receiver},
};
use serde_json::json;
use sqlx::PgPool;
use support::TestResponse;
use uuid::Uuid;

const SECRET: &str = "fake-gateway-secret";

struct App {
    state: AppState,
    router: Router,
    _fake: FakeGateway,
}

async fn app(pool: &PgPool, enabled: bool) -> App {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let overrides = [(
        "OCR_WEBHOOK_ENABLED",
        if enabled { "true" } else { "false" },
    )];
    let state = support::gateway_state(pool, &overrides, &fake.base_url(), fake.config());
    App {
        router: http::router(state.clone()),
        state,
        _fake: fake,
    }
}

fn ts_now() -> i64 {
    Utc::now().timestamp()
}

/// A correctly signed delivery of exactly `body`.
fn delivery(body: &[u8], ts: i64) -> Request<Body> {
    let sig = receiver::sign(SECRET, &ts.to_string(), body);
    Request::post("/webhooks/ocr")
        .header("content-type", "application/json")
        .header("x-timestamp", ts.to_string())
        .header("x-signature", sig)
        .body(Body::from(body.to_vec()))
        .unwrap()
}

async fn post(app: &App, req: Request<Body>) -> TestResponse {
    support::send(&app.router, req).await
}

async fn stored(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM webhook_events")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn signature_matches_an_independent_computation() {
    // Computed with Python's hmac module.
    let body = br#"{"eventId":"evt-1","type":"OCR_SUCCESS"}"#;
    assert_eq!(
        receiver::sign(SECRET, "1704470400", body),
        "a23c414f57b970ad6effcd39790b4f2e8f5fcc147614404fd95fa94d945182ea"
    );
}

/// Spec "Disabled by default".
#[sqlx::test]
async fn disabled_means_404_and_nothing_stored(pool: PgPool) {
    let app = app(&pool, false).await;
    let r = post(
        &app,
        delivery(br#"{"eventId":"e1","type":"OCR_SUCCESS"}"#, ts_now()),
    )
    .await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (StatusCode::NOT_FOUND, json!("NOT_FOUND"))
    );
    assert_eq!(stored(&pool).await, 0);
}

/// Spec "Oversized webhook body" and the pre-signature limits.
#[sqlx::test]
async fn limits_are_checked_before_the_signature(pool: PgPool) {
    let app = app(&pool, true).await;
    let big = vec![b' '; 1024 * 1024];
    // Unsigned, so a 413 proves the size was checked first.
    let mut req = Request::post("/webhooks/ocr")
        .header("content-type", "application/json")
        .body(Body::from(big.clone()))
        .unwrap();
    assert_eq!(
        post(
            &app,
            std::mem::replace(&mut req, Request::get("/").body(Body::empty()).unwrap())
        )
        .await
        .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    // Declared length over the limit, with a streamed body of unknown length too.
    assert_eq!(
        post(&app, delivery(&big, ts_now())).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let chunked = Request::post("/webhooks/ocr")
        .header("content-type", "application/json")
        .body(Body::from_stream(futures::stream::iter(vec![Ok::<
            _,
            std::io::Error,
        >(
            bytes::Bytes::from(big),
        )])))
        .unwrap();
    assert_eq!(
        post(&app, chunked).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    // Content type.
    let mut req = delivery(br#"{"eventId":"e1","type":"OCR_SUCCESS"}"#, ts_now());
    req.headers_mut()
        .insert("content-type", "text/plain".parse().unwrap());
    assert_eq!(
        post(&app, req).await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let mut req = delivery(br#"{"eventId":"e1","type":"OCR_SUCCESS"}"#, ts_now());
    req.headers_mut().insert(
        "content-type",
        "application/json; charset=utf-8".parse().unwrap(),
    );
    assert_eq!(post(&app, req).await.status, StatusCode::OK);

    // Method.
    let get = Request::get("/webhooks/ocr").body(Body::empty()).unwrap();
    assert_eq!(post(&app, get).await.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(stored(&pool).await, 1);
}

/// Spec "Valid signature", "Re-serialized body", "Missing signature", "Old delivery".
#[sqlx::test]
async fn signature_and_replay_window(pool: PgPool) {
    let app = app(&pool, true).await;
    let body = br#"{"eventId":"evt-1","type":"OCR_SUCCESS"}"#;

    let ok = post(&app, delivery(body, ts_now())).await;
    assert_eq!(
        (ok.status, ok.json()),
        (StatusCode::OK, json!({"status": "ok"}))
    );
    assert_eq!(stored(&pool).await, 1);

    // Same JSON meaning, different bytes, original signature.
    let ts = ts_now();
    let sig = receiver::sign(SECRET, &ts.to_string(), body);
    let reserialized = br#"{ "type": "OCR_SUCCESS", "eventId": "evt-2" }"#;
    let req = Request::post("/webhooks/ocr")
        .header("content-type", "application/json")
        .header("x-timestamp", ts.to_string())
        .header("x-signature", sig.clone())
        .body(Body::from(reserialized.to_vec()))
        .unwrap();
    let r = post(&app, req).await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (StatusCode::UNAUTHORIZED, json!("UNAUTHORIZED"))
    );

    // Missing signature / timestamp, garbage signature, wrong secret.
    for strip in ["x-signature", "x-timestamp"] {
        let mut req = delivery(body, ts_now());
        req.headers_mut().remove(strip);
        assert_eq!(
            post(&app, req).await.status,
            StatusCode::UNAUTHORIZED,
            "{strip}"
        );
    }
    let mut req = delivery(body, ts_now());
    req.headers_mut()
        .insert("x-signature", "not-hex".parse().unwrap());
    assert_eq!(post(&app, req).await.status, StatusCode::UNAUTHORIZED);
    let ts = ts_now();
    let req = Request::post("/webhooks/ocr")
        .header("content-type", "application/json")
        .header("x-timestamp", ts.to_string())
        .header(
            "x-signature",
            receiver::sign("other-secret", &ts.to_string(), body),
        )
        .body(Body::from(body.to_vec()))
        .unwrap();
    assert_eq!(post(&app, req).await.status, StatusCode::UNAUTHORIZED);

    // The window: 301 s old is refused (even though correctly signed); 290 s is fine.
    let old = post(
        &app,
        delivery(br#"{"eventId":"old","type":"OCR_SUCCESS"}"#, ts_now() - 301),
    )
    .await;
    assert_eq!(old.status, StatusCode::UNAUTHORIZED);
    let future = post(
        &app,
        delivery(
            br#"{"eventId":"future","type":"OCR_SUCCESS"}"#,
            ts_now() + 301,
        ),
    )
    .await;
    assert_eq!(future.status, StatusCode::UNAUTHORIZED);
    let edge = post(
        &app,
        delivery(
            br#"{"eventId":"edge","type":"OCR_SUCCESS"}"#,
            ts_now() - 290,
        ),
    )
    .await;
    assert_eq!(edge.status, StatusCode::OK);
    // Millisecond timestamps are understood.
    let ms = ts_now() * 1000;
    assert_eq!(
        post(
            &app,
            delivery(br#"{"eventId":"ms","type":"OCR_SUCCESS"}"#, ms)
        )
        .await
        .status,
        StatusCode::OK
    );

    // Only verified events were stored, and the unverified ones were not processed.
    let ids: Vec<String> =
        sqlx::query_scalar("SELECT event_id FROM webhook_events ORDER BY event_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(ids, ["edge", "evt-1", "ms"]);
}

/// A verified delivery that is not a usable event.
#[sqlx::test]
async fn verified_but_malformed_bodies_are_400(pool: PgPool) {
    let app = app(&pool, true).await;
    for body in [
        &b"[1,2]"[..],
        b"not json",
        br#"{"type":"OCR_SUCCESS"}"#,
        br#"{"eventId":"","type":"x"}"#,
    ] {
        let r = post(&app, delivery(body, ts_now())).await;
        assert_eq!(
            r.status,
            StatusCode::BAD_REQUEST,
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    // eventId may come from X-Event-Id.
    let mut req = delivery(br#"{"type":"OCR_SUCCESS"}"#, ts_now());
    req.headers_mut()
        .insert("x-event-id", "from-header".parse().unwrap());
    assert_eq!(post(&app, req).await.status, StatusCode::OK);
    assert_eq!(stored(&pool).await, 1);
}

async fn processing_job(pool: &PgPool, trace: &str) -> Uuid {
    let owner = Owner::User(support::test_user(pool, &format!("u-{trace}")).await);
    let id = repo::insert(
        pool,
        &NewJob {
            owner,
            filename: "a.pdf",
            media_type: MediaType::Pdf,
            size_bytes: 1,
            pages: 1,
            handwritten: false,
        },
    )
    .await
    .unwrap();
    assert!(repo::record_upload(pool, id, trace, None).await.unwrap());
    id
}

fn event(id: &str, kind: &str, trace_field: (&str, &str), at: &str) -> Vec<u8> {
    json!({"eventId": id, "type": kind, trace_field.0: trace_field.1, "occurredAt": at})
        .to_string()
        .into_bytes()
}

async fn outcome(pool: &PgPool, id: &str) -> (Option<String>, bool) {
    sqlx::query_as(
        "SELECT outcome, processed_at IS NOT NULL FROM webhook_events WHERE event_id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Spec "Ack before processing", "Duplicate delivery", "Out-of-order events".
#[sqlx::test]
async fn ack_first_then_process_once_in_order(pool: PgPool) {
    let app = app(&pool, true).await;
    let job = processing_job(&pool, "TR-WH").await;

    let success = event(
        "e-success",
        "OCR_SUCCESS",
        ("traceId", "TR-WH"),
        "2026-11-04T10:15:30Z",
    );
    assert_eq!(
        post(&app, delivery(&success, ts_now())).await.status,
        StatusCode::OK
    );
    // Acknowledged while still unprocessed.
    assert_eq!(outcome(&pool, "e-success").await, (None, false));
    assert_eq!(
        repo::get(&pool, job).await.unwrap().unwrap().status,
        JobStatus::Processing
    );

    // Duplicate delivery: 200 both times, one row.
    assert_eq!(
        post(&app, delivery(&success, ts_now())).await.status,
        StatusCode::OK
    );
    assert_eq!(stored(&pool).await, 1);

    assert_eq!(processor::process_batch(&pool).await.unwrap(), 1);
    assert_eq!(
        outcome(&pool, "e-success").await,
        (Some("applied".into()), true)
    );
    let j = repo::get(&pool, job).await.unwrap().unwrap();
    assert_eq!(j.status, JobStatus::Completed);
    assert_eq!(j.upstream_status.as_deref(), Some("OCR_SUCCESS"));
    assert_eq!(
        j.last_event_at.unwrap().to_rfc3339(),
        "2026-11-04T10:15:30+00:00"
    );

    // An older OCR_QUEUED arrives afterwards: the job stays completed.
    let queued = event(
        "e-queued",
        "OCR_QUEUED",
        ("traceId", "TR-WH"),
        "2026-11-04T10:14:00Z",
    );
    assert_eq!(
        post(&app, delivery(&queued, ts_now())).await.status,
        StatusCode::OK
    );
    assert_eq!(processor::process_batch(&pool).await.unwrap(), 1);
    assert_eq!(
        outcome(&pool, "e-queued").await,
        (Some("ignored".into()), true)
    );
    assert_eq!(
        repo::get(&pool, job).await.unwrap().unwrap().status,
        JobStatus::Completed
    );

    // Re-delivering the first event after processing changes nothing and queues no work.
    assert_eq!(
        post(&app, delivery(&success, ts_now())).await.status,
        StatusCode::OK
    );
    assert_eq!(processor::process_batch(&pool).await.unwrap(), 0);
    let history = repo::events(&pool, job).await.unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|e| e.status == JobStatus::Completed)
            .count(),
        1,
        "updated only once"
    );
}

#[sqlx::test]
async fn queued_event_older_than_the_current_state_is_ignored_and_newer_applies(pool: PgPool) {
    let app = app(&pool, true).await;
    let job = processing_job(&pool, "TR-ORD").await;
    for (id, kind, at) in [
        ("a", "OCR_QUEUED", "2026-11-04T10:10:00Z"),
        ("b", "OCR_PROCESSING", "2026-11-04T10:05:00Z"),
        ("c", "OCR_FAILURE", "2026-11-04T10:20:00Z"),
    ] {
        let body = event(id, kind, ("traceId", "TR-ORD"), at);
        assert_eq!(
            post(&app, delivery(&body, ts_now())).await.status,
            StatusCode::OK
        );
        processor::process_batch(&pool).await.unwrap();
    }
    assert_eq!(outcome(&pool, "a").await.0.as_deref(), Some("applied"));
    assert_eq!(
        outcome(&pool, "b").await.0.as_deref(),
        Some("ignored"),
        "older than the queued event"
    );
    assert_eq!(outcome(&pool, "c").await.0.as_deref(), Some("applied"));
    let j = repo::get(&pool, job).await.unwrap().unwrap();
    assert_eq!(
        (j.status, j.error_code.as_deref()),
        (JobStatus::Failed, Some("GATEWAY_OCR_FAILED"))
    );
}

/// Spec "Event for unknown trace", plus the `taskId` fallback and unusable events.
#[sqlx::test]
async fn unmatched_traces_are_recorded_without_touching_jobs(pool: PgPool) {
    let app = app(&pool, true).await;
    let job = processing_job(&pool, "TR-REAL").await;
    let before = repo::events(&pool, job).await.unwrap().len();

    let deliveries: Vec<Vec<u8>> = vec![
        event(
            "ghost",
            "OCR_SUCCESS",
            ("traceId", "TR-NOBODY"),
            "2026-11-04T10:00:00Z",
        ),
        event(
            "by-task",
            "OCR_QUEUED",
            ("taskId", "TR-REAL"),
            "2026-11-04T10:01:00Z",
        ),
        json!({"eventId": "no-trace", "type": "OCR_SUCCESS"})
            .to_string()
            .into_bytes(),
        json!({"eventId": "no-type", "traceId": "TR-REAL"})
            .to_string()
            .into_bytes(),
    ];
    for d in &deliveries {
        assert_eq!(
            post(&app, delivery(d, ts_now())).await.status,
            StatusCode::OK
        );
    }
    assert_eq!(processor::process_batch(&pool).await.unwrap(), 4);

    assert_eq!(
        outcome(&pool, "ghost").await,
        (Some("unmatched".into()), true)
    );
    assert_eq!(
        outcome(&pool, "by-task").await.0.as_deref(),
        Some("applied"),
        "taskId is the fallback"
    );
    assert_eq!(
        outcome(&pool, "no-trace").await.0.as_deref(),
        Some("invalid")
    );
    assert_eq!(
        outcome(&pool, "no-type").await.0.as_deref(),
        Some("invalid")
    );
    let j = repo::get(&pool, job).await.unwrap().unwrap();
    assert_eq!(j.status, JobStatus::Queued);
    assert_eq!(
        repo::events(&pool, job).await.unwrap().len(),
        before + 1,
        "only the matched event changed the job"
    );
}

/// The background processor wakes on a new event and does not wait for the sweep.
#[sqlx::test]
async fn background_processor_picks_events_up(pool: PgPool) {
    let app = app(&pool, true).await;
    let job = processing_job(&pool, "TR-BG").await;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let task = processor::spawn(app.state.clone(), shutdown.clone());
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = event(
        "bg",
        "OCR_SUCCESS",
        ("traceId", "TR-BG"),
        &(Utc::now() - Duration::seconds(1)).to_rfc3339(),
    );
    assert_eq!(
        post(&app, delivery(&body, ts_now())).await.status,
        StatusCode::OK
    );
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while repo::get(&pool, job).await.unwrap().unwrap().status != JobStatus::Completed {
        assert!(
            tokio::time::Instant::now() < deadline,
            "processor did not run"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    shutdown.cancel();
    task.await.unwrap();
}
