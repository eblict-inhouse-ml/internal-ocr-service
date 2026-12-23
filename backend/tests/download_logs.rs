//! Task 8.6 / service-operations spec "OCR content excluded": no log line
//! carries OCR output. The only test in its binary: tracing's callsite state
//! is process-wide, and tests running alongside would race the capture.
#![allow(clippy::unwrap_used)]

mod support;

use axum::{
    body::Bytes,
    extract::{Path, State},
    routing::get,
    Router,
};
use chrono::Utc;
use fake_gateway::{DownloadReply, FakeGateway, FakeGatewayConfig};
use ocr_backend::{
    app::AppState,
    audit::Actor,
    http::middleware,
    jobs::{
        repo::{self, EventSource, JobStatus, NewJob, Owner, Transition},
        service::{self, Caller},
        validation::MediaType,
    },
};
use sqlx::PgPool;
use tracing::instrument::WithSubscriber as _;
use uuid::Uuid;

#[sqlx::test]
async fn ocr_text_never_reaches_the_logs(pool: PgPool) {
    let (logs, dispatch) = support::log_dispatch();
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let state = support::gateway_state(&pool, &[], &fake.base_url(), fake.config());
    let user = support::test_user(&pool, "alice").await;
    let who = Caller {
        owner: Owner::User(user),
        actor: Actor::User(user),
        source_ip: None,
    };

    let id = repo::insert(
        &pool,
        &NewJob {
            owner: who.owner,
            filename: "a.pdf",
            media_type: MediaType::Pdf,
            size_bytes: 1,
            pages: 1,
            handwritten: false,
        },
    )
    .await
    .unwrap();
    assert!(repo::record_upload(&pool, id, "TR-LOG", Some("1"))
        .await
        .unwrap());
    let done = Transition::new(JobStatus::Completed, EventSource::Sse, Utc::now());
    assert!(repo::apply_transition(&pool, id, &done).await.unwrap());

    let secret = format!("OCR-TEXT-{}", Uuid::new_v4().simple());
    fake.script(|s| {
        s.download.insert(
            ("TR-LOG".into(), "txt".into()),
            DownloadReply::Body(Bytes::from(secret.clone())),
        );
    });
    let router = Router::new()
        .route(
            "/jobs/{id}/result",
            get(move |State(state): State<AppState>, Path(id): Path<Uuid>| {
                let who = who.clone();
                async move { service::download(&state, &who, id, "txt").await }
            }),
        )
        .layer(axum::middleware::from_fn(middleware::normalize_errors))
        .layer(axum::middleware::from_fn(middleware::request_context))
        .with_state(state);

    let resp = support::get(&router, &format!("/jobs/{id}/result"))
        .with_subscriber(dispatch)
        .await;
    assert_eq!(resp.text(), secret);

    let captured = logs.contents();
    assert!(
        captured.contains("request completed") && captured.contains("job.download"),
        "logs were captured: {captured}"
    );
    assert!(!captured.contains(&secret), "OCR text found in logs");
}
