//! Task 8.6: result download passthrough.
#![allow(clippy::unwrap_used)]

mod support;

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{Request, StatusCode},
    routing::get,
    Router,
};
use chrono::Utc;
use fake_gateway::{DownloadReply, Endpoint, FakeGateway, FakeGatewayConfig};
use futures::StreamExt as _;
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
use support::{get as get_req, TestResponse};
use tokio::sync::Notify;
use tower::ServiceExt as _;
use uuid::Uuid;

const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

struct Harness {
    fake: FakeGateway,
    state: AppState,
    owner: Owner,
}

async fn harness(pool: &PgPool) -> Harness {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let state = support::gateway_state(pool, &[], &fake.base_url(), fake.config());
    let owner = Owner::User(support::test_user(pool, "alice").await);
    Harness { fake, state, owner }
}

fn caller(owner: Owner) -> Caller {
    let Owner::User(id) = owner else {
        unreachable!()
    };
    Caller {
        owner,
        actor: Actor::User(id),
        source_ip: Some("10.20.1.5".parse().unwrap()),
    }
}

fn app(state: &AppState, who: Caller) -> Router {
    Router::new()
        .route(
            "/jobs/{id}/result",
            get(
                move |State(state): State<AppState>,
                      Path(id): Path<Uuid>,
                      Query(q): Query<HashMap<String, String>>| {
                    let who = who.clone();
                    async move {
                        let format = q.get("format").map_or("", String::as_str);
                        service::download(&state, &who, id, format).await
                    }
                },
            ),
        )
        .layer(axum::middleware::from_fn(middleware::normalize_errors))
        .layer(axum::middleware::from_fn(middleware::request_context))
        .with_state(state.clone())
}

async fn job(pool: &PgPool, owner: Owner, trace: &str, filename: &str) -> Uuid {
    let id = repo::insert(
        pool,
        &NewJob {
            owner,
            filename,
            media_type: MediaType::Pdf,
            size_bytes: 10,
            pages: 1,
            handwritten: false,
        },
    )
    .await
    .unwrap();
    assert!(repo::record_upload(pool, id, trace, Some("1"))
        .await
        .unwrap());
    id
}

async fn complete(pool: &PgPool, id: Uuid) {
    let t = Transition::new(JobStatus::Completed, EventSource::Sse, Utc::now());
    assert!(repo::apply_transition(pool, id, &t).await.unwrap());
}

async fn completed_job(pool: &PgPool, owner: Owner, trace: &str) -> Uuid {
    let id = job(pool, owner, trace, "নথি ২০২৬.pdf").await;
    complete(pool, id).await;
    id
}

async fn fetch(router: &Router, id: Uuid, format: &str) -> TestResponse {
    get_req(router, &format!("/jobs/{id}/result?format={format}")).await
}

async fn audit_rows(pool: &PgPool) -> Vec<(String, String, serde_json::Value)> {
    sqlx::query_as(
        "SELECT target_id, outcome, details FROM audit_log WHERE action = 'job.download' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Spec "Download txt", "Download docx after txt", "Second format without reprocessing".
#[sqlx::test]
async fn txt_then_docx_without_reprocessing(pool: PgPool) {
    let h = harness(&pool).await;
    let id = completed_job(&pool, h.owner, "TR-DL").await;
    let router = app(&h.state, caller(h.owner));

    let txt = fetch(&router, id, "txt").await;
    assert_eq!(txt.status, StatusCode::OK, "{}", txt.text());
    assert_eq!(txt.text(), "OCR result for TR-DL as txt\n");
    assert_eq!(
        txt.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        txt.header("content-disposition"),
        Some(
            "attachment; filename*=UTF-8''%E0%A6%A8%E0%A6%A5%E0%A6%BF%20%E0%A7%A8%E0%A7%A6%E0%A7%A8%E0%A7%AC.txt"
        )
    );
    assert_eq!(txt.header("cache-control"), Some("no-store"));
    assert_eq!(txt.header("x-content-type-options"), Some("nosniff"));

    let docx = fetch(&router, id, "docx").await;
    assert_eq!(docx.status, StatusCode::OK);
    assert_eq!(docx.text(), "OCR result for TR-DL as docx\n");
    assert_eq!(docx.header("content-type"), Some(DOCX));
    assert!(docx
        .header("content-disposition")
        .unwrap()
        .ends_with(".docx"));

    let calls = h.fake.calls();
    let downloads: Vec<_> = calls
        .iter()
        .filter(|c| c.endpoint == Some(Endpoint::Download))
        .map(|c| (c.path.as_str(), c.query.as_deref(), c.authorized))
        .collect();
    assert_eq!(
        downloads,
        [
            (
                "/dev/api/ocr/download/TR-DL",
                Some("projectId=1&outputFileType=txt&layoutAlgorithm=1"),
                true,
            ),
            (
                "/dev/api/ocr/download/TR-DL",
                Some("projectId=1&outputFileType=docx&layoutAlgorithm=1"),
                true,
            ),
        ]
    );
    assert_eq!(h.fake.calls_to(Endpoint::Upload), 0, "no new upload");
    assert_eq!(h.fake.calls_to(Endpoint::SseStatus), 0);

    // Spec "Download audited".
    let audits = audit_rows(&pool).await;
    assert_eq!(audits.len(), 2);
    assert_eq!(audits[0].0, id.to_string());
    assert_eq!(audits[0].1, "success");
    assert_eq!(audits[0].2["format"], "txt");
    assert_eq!(audits[1].2["format"], "docx");
}

/// Spec "Not ready".
#[sqlx::test]
async fn unfinished_job_is_409(pool: PgPool) {
    let h = harness(&pool).await;
    let id = job(&pool, h.owner, "TR-BUSY", "a.pdf").await;
    let resp = fetch(&app(&h.state, caller(h.owner)), id, "txt").await;
    assert_eq!(resp.status, StatusCode::CONFLICT);
    assert_eq!(resp.json()["code"], "JOB_NOT_COMPLETED");
    assert!(h.fake.calls().is_empty());
}

/// Spec "Unsupported format".
#[sqlx::test]
async fn unsupported_formats_are_400(pool: PgPool) {
    let h = harness(&pool).await;
    let id = completed_job(&pool, h.owner, "TR-FMT").await;
    let router = app(&h.state, caller(h.owner));
    for format in ["pdf", "TXT", "", "txt%00", "../txt"] {
        let resp = fetch(&router, id, format).await;
        assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{format}");
        assert_eq!(resp.json()["code"], "UNSUPPORTED_FORMAT", "{format}");
    }
    assert!(h.fake.calls().is_empty());
}

#[sqlx::test]
async fn other_owner_gets_404(pool: PgPool) {
    let h = harness(&pool).await;
    let id = completed_job(&pool, h.owner, "TR-OWN").await;
    let mallory = Owner::User(support::test_user(&pool, "mallory").await);
    let resp = fetch(&app(&h.state, caller(mallory)), id, "txt").await;
    assert_eq!(resp.status, StatusCode::NOT_FOUND);
    assert_eq!(resp.json()["code"], "JOB_NOT_FOUND");
    assert!(h.fake.calls().is_empty());
}

#[sqlx::test]
async fn expired_upstream_result_is_410(pool: PgPool) {
    let h = harness(&pool).await;
    let router = app(&h.state, caller(h.owner));
    for (i, code) in [404_u16, 410].into_iter().enumerate() {
        let trace = format!("TR-GONE-{i}");
        let id = completed_job(&pool, h.owner, &trace).await;
        h.fake.script(|s| {
            s.download
                .insert((trace.clone(), "txt".into()), DownloadReply::Status(code));
        });
        let resp = fetch(&router, id, "txt").await;
        assert_eq!(resp.status, StatusCode::GONE, "upstream {code}");
        assert_eq!(resp.json()["code"], "RESULT_UNAVAILABLE");
    }
    let audits = audit_rows(&pool).await;
    assert!(audits
        .iter()
        .all(|(_, outcome, d)| outcome == "failure" && d["errorCode"] == "RESULT_UNAVAILABLE"));
}

/// The body is passed through as it arrives, not buffered first.
#[sqlx::test]
async fn result_streams_through(pool: PgPool) {
    let h = harness(&pool).await;
    let id = completed_job(&pool, h.owner, "TR-STREAM").await;
    let gate = Arc::new(Notify::new());
    h.fake.script(|s| {
        s.download.insert(
            ("TR-STREAM".into(), "txt".into()),
            DownloadReply::Gated {
                first: Bytes::from_static(b"first half, "),
                rest: Bytes::from_static(b"second half"),
                gate: gate.clone(),
            },
        );
    });
    let req = Request::get(format!("/jobs/{id}/result?format=txt"))
        .body(Body::empty())
        .unwrap();
    let resp = app(&h.state, caller(h.owner)).oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(5), body.next())
        .await
        .expect("first chunk arrives while the upstream is still sending")
        .unwrap()
        .unwrap();
    assert_eq!(&first[..], b"first half, ");
    gate.notify_one();
    let mut rest = Vec::new();
    while let Some(chunk) = body.next().await {
        rest.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(rest, b"second half");
}
