//! Task 8.2: the submit flow against the fake gateway.
//! Change add-handwritten-flag, task 2.2: the flag reaches the job row.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use axum::{
    extract::{DefaultBodyLimit, Multipart, State},
    http::StatusCode,
    routing::post,
    Router,
};
use chrono::Utc;
use fake_gateway::{Endpoint, FakeGateway, FakeGatewayConfig, UploadReply};
use ocr_backend::{
    app::AppState,
    audit::Actor,
    http::middleware,
    jobs::{
        repo::{self, EventSource, JobStatus, Owner, Transition},
        service::{self, Caller, UploadPermit},
        validation::MediaType,
    },
};
use sqlx::{PgPool, Row};
use support::{
    fixture, multipart_file, multipart_handwritten, multipart_post, send, TestResponse,
    MULTIPART_BOUNDARY,
};
use tower::ServiceExt as _;
use tower_http::limit::RequestBodyLimitLayer;
use uuid::Uuid;

struct Harness {
    fake: FakeGateway,
    state: AppState,
    pool: PgPool,
}

async fn harness(pool: &PgPool, overrides: &[(&str, &str)]) -> Harness {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let base = fake.base_url();
    Harness {
        state: state_for(pool, overrides, &base, fake.config()),
        fake,
        pool: pool.clone(),
    }
}

fn state_for(
    pool: &PgPool,
    overrides: &[(&str, &str)],
    base_url: &str,
    fake: &FakeGatewayConfig,
) -> AppState {
    support::gateway_state(pool, overrides, base_url, fake)
}

/// The handler the web and machine routes will mount (tasks 9.6 / 10.7).
fn app(state: &AppState, who: Caller) -> Router {
    let limit = state.config.http.body_limit_bytes;
    Router::new()
        .route(
            "/jobs",
            post(move |State(state): State<AppState>, multipart: Multipart| {
                let who = who.clone();
                async move {
                    let permit = UploadPermit::try_acquire(&state)?;
                    service::submit(&state, &who, permit, multipart).await
                }
            }),
        )
        .layer(DefaultBodyLimit::max(limit))
        .layer(RequestBodyLimitLayer::new(limit))
        .layer(axum::middleware::from_fn(middleware::normalize_errors))
        .layer(axum::middleware::from_fn(middleware::request_context))
        .with_state(state.clone())
}

async fn user(pool: &PgPool, name: &str) -> Caller {
    let id = support::test_user(pool, name).await;
    Caller {
        owner: Owner::User(id),
        actor: Actor::User(id),
        source_ip: Some("10.20.1.5".parse().unwrap()),
    }
}

async fn submit(router: &Router, filename: &str, data: &[u8]) -> TestResponse {
    send(
        router,
        multipart_post("/jobs", multipart_file(filename, data)),
    )
    .await
}

/// `image.png` with a `tEXt` chunk carrying `marker`, so retention checks can
/// look for the document's content.
fn marked_png(marker: &str) -> Vec<u8> {
    let png = fixture("image.png");
    let (body, iend) = png.split_at(png.len() - 12);
    let data = [b"Comment\0".as_slice(), marker.as_bytes()].concat();
    let mut out = body.to_vec();
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    out.extend_from_slice(b"tEXt");
    out.extend_from_slice(&data);
    out.extend_from_slice(&[0; 4]); // CRC: nothing on our side checks it
    out.extend_from_slice(iend);
    out
}

/// Tables (any column, text or bytea) that contain `marker`.
async fn tables_containing(pool: &PgPool, marker: &str) -> Vec<String> {
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT tablename::text FROM pg_tables WHERE schemaname = 'public'")
            .fetch_all(pool)
            .await
            .unwrap();
    let mut hits = Vec::new();
    for table in tables {
        let found: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM \"{table}\" AS t WHERE t::text LIKE $1 OR t::text LIKE $2)"
        ))
        .bind(format!("%{marker}%"))
        .bind(format!("%{}%", hex::encode(marker)))
        .fetch_one(pool)
        .await
        .unwrap();
        if found {
            hits.push(table);
        }
    }
    hits
}

/// Files under the temp dir, changed since `since`, whose bytes contain `marker`.
fn temp_files_containing(since: SystemTime, marker: &str) -> Vec<String> {
    fn walk(dir: &Path, since: SystemTime, needle: &[u8], hits: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                walk(&path, since, needle, hits);
            } else if meta.is_file()
                && meta.len() < 256 * 1024 * 1024
                && meta.modified().is_ok_and(|m| m >= since)
                && std::fs::read(&path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
            {
                hits.push(path.display().to_string());
            }
        }
    }
    let mut hits = Vec::new();
    walk(&std::env::temp_dir(), since, marker.as_bytes(), &mut hits);
    hits
}

fn assert_not_retained(hits_db: &[String], hits_tmp: &[String]) {
    assert!(hits_db.is_empty(), "document content in tables {hits_db:?}");
    assert!(
        hits_tmp.is_empty(),
        "document content in temp files {hits_tmp:?}"
    );
}

async fn job_ids(pool: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM jobs ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn successful_submission(pool: PgPool) {
    let started = SystemTime::now();
    let h = harness(&pool, &[]).await;
    let who = user(&pool, "alice").await;
    let router = app(&h.state, who.clone());
    let marker = format!("DOC-MARKER-{}", Uuid::new_v4().simple());
    let png = marked_png(&marker);

    // Spec "Extension mismatch but valid content": a PNG named .jpg.
    let resp = submit(&router, "scan.jpg", &png).await;
    assert_eq!(resp.status, StatusCode::ACCEPTED, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body.as_object().unwrap().len(), 3, "{body}");
    assert_eq!(body["status"], "processing");
    assert_eq!(body["pages"], 1);
    let id: Uuid = body["id"].as_str().unwrap().parse().unwrap();

    let job = repo::get(&h.pool, id).await.unwrap().unwrap();
    assert_eq!(job.owner, who.owner);
    assert_eq!(job.status, JobStatus::Processing);
    assert_eq!(job.media_type, MediaType::Png);
    assert_eq!(job.filename, "scan.jpg");
    assert_eq!(job.size_bytes, i64::try_from(png.len()).unwrap());
    assert_eq!(job.upstream_trace_id.as_deref(), Some("TRACE00000001"));
    assert_eq!(job.upstream_project_id.as_deref(), Some("1"));
    let statuses: Vec<_> = repo::events(&h.pool, id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.status)
        .collect();
    assert_eq!(statuses, [JobStatus::Submitting, JobStatus::Processing]);

    let uploads: Vec<_> = h
        .fake
        .calls()
        .into_iter()
        .filter(|c| c.endpoint == Some(Endpoint::Upload))
        .collect();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].authorized);
    assert_eq!(
        uploads[0].upload_fields,
        ["file"],
        "no email or other fields"
    );
    assert_eq!(uploads[0].upload_bytes, png.len());

    let audit = sqlx::query(
        "SELECT actor_kind, actor_id, target_id, host(source_ip) AS ip, outcome, details
         FROM audit_log WHERE action = 'job.submit'",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(audit.get::<String, _>("actor_kind"), "user");
    assert_eq!(audit.get::<String, _>("target_id"), id.to_string());
    assert_eq!(audit.get::<String, _>("ip"), "10.20.1.5");
    assert_eq!(audit.get::<String, _>("outcome"), "success");
    let details: serde_json::Value = audit.get("details");
    assert_eq!(details["pages"], 1);
    assert_eq!(details["mediaType"], "image/png");

    tokio::time::timeout(Duration::from_secs(1), h.state.tracker_wake.notified())
        .await
        .expect("the tracker is woken for the new job");
    assert_eq!(h.state.upload_slots.available_permits(), 4, "slot released");

    // Spec "Document not retained".
    assert_not_retained(
        &tables_containing(&h.pool, &marker).await,
        &temp_files_containing(started, &marker),
    );
}

#[sqlx::test]
async fn pdf_reports_its_page_count(pool: PgPool) {
    let h = harness(&pool, &[]).await;
    let router = app(&h.state, user(&pool, "bob").await);
    let resp = submit(&router, "report.pdf", &fixture("pdf-6-pages.pdf")).await;
    assert_eq!(resp.status, StatusCode::ACCEPTED, "{}", resp.text());
    assert_eq!(resp.json()["pages"], 6);
}

/// Spec "Permission-restricted PDF": accepted with its page count.
#[sqlx::test]
async fn permission_restricted_pdf_is_accepted(pool: PgPool) {
    let h = harness(&pool, &[]).await;
    let router = app(&h.state, user(&pool, "rita").await);
    let resp = submit(
        &router,
        "restricted.pdf",
        &fixture("pdf-restricted-aes.pdf"),
    )
    .await;
    assert_eq!(resp.status, StatusCode::ACCEPTED, "{}", resp.text());
    assert_eq!(resp.json()["pages"], 3);
    assert_eq!(h.fake.calls_to(Endpoint::Upload), 1);
}

#[sqlx::test]
async fn busy_when_every_upload_slot_is_taken(pool: PgPool) {
    let h = harness(&pool, &[("OCR_MAX_CONCURRENT_UPLOADS", "1")]).await;
    let router = app(&h.state, user(&pool, "carol").await);

    let held = UploadPermit::try_acquire(&h.state).unwrap();
    let resp = submit(&router, "a.png", &fixture("image.png")).await;
    assert_eq!(resp.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.json()["code"], "BUSY");
    assert_eq!(resp.header("retry-after"), Some("5"));
    assert_eq!(h.fake.calls_to(Endpoint::Upload), 0);
    assert!(job_ids(&h.pool).await.is_empty());

    drop(held);
    let resp = submit(&router, "a.png", &fixture("image.png")).await;
    assert_eq!(resp.status, StatusCode::ACCEPTED, "{}", resp.text());
}

#[sqlx::test]
async fn active_job_cap_per_principal(pool: PgPool) {
    let h = harness(&pool, &[("OCR_MAX_ACTIVE_JOBS_PER_PRINCIPAL", "2")]).await;
    let dave = user(&pool, "dave").await;
    let router = app(&h.state, dave.clone());
    let png = fixture("image.png");

    for _ in 0..2 {
        assert_eq!(
            submit(&router, "a.png", &png).await.status,
            StatusCode::ACCEPTED
        );
    }
    let resp = submit(&router, "a.png", &png).await;
    assert_eq!(resp.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(resp.json()["code"], "TOO_MANY_ACTIVE_JOBS");
    assert_eq!(
        h.fake.calls_to(Endpoint::Upload),
        2,
        "rejected before the gateway"
    );
    assert_eq!(job_ids(&h.pool).await.len(), 2);

    // Another principal has its own allowance.
    let other = app(&h.state, user(&pool, "erin").await);
    assert_eq!(
        submit(&other, "a.png", &png).await.status,
        StatusCode::ACCEPTED
    );

    // A finished job frees a place.
    let first = job_ids(&h.pool).await[0];
    let done = Transition::new(JobStatus::Completed, EventSource::Sse, Utc::now());
    assert!(repo::apply_transition(&h.pool, first, &done).await.unwrap());
    assert_eq!(
        submit(&router, "a.png", &png).await.status,
        StatusCode::ACCEPTED
    );
}

#[sqlx::test]
async fn concurrent_submissions_cannot_exceed_the_cap(pool: PgPool) {
    let h = harness(
        &pool,
        &[
            ("OCR_MAX_ACTIVE_JOBS_PER_PRINCIPAL", "2"),
            ("OCR_MAX_CONCURRENT_UPLOADS", "8"),
        ],
    )
    .await;
    let router = app(&h.state, user(&pool, "frank").await);
    let png = fixture("image.png");
    let results = futures::future::join_all((0..6).map(|_| submit(&router, "a.png", &png))).await;
    let accepted = results
        .iter()
        .filter(|r| r.status == StatusCode::ACCEPTED)
        .count();
    let capped = results
        .iter()
        .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!((accepted, capped), (2, 4));
    assert_eq!(h.fake.calls_to(Endpoint::Upload), 2);
}

/// Spec "Gateway unavailable at submission".
#[sqlx::test]
async fn gateway_down_gives_502_and_a_failed_job(pool: PgPool) {
    let started = SystemTime::now();
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let state = state_for(
        &pool,
        &[],
        &format!("http://{closed}/dev"),
        &FakeGatewayConfig::default(),
    );
    let router = app(&state, user(&pool, "grace").await);
    let marker = format!("DOC-MARKER-{}", Uuid::new_v4().simple());

    let resp = submit(&router, "a.png", &marked_png(&marker)).await;
    assert_eq!(resp.status, StatusCode::BAD_GATEWAY, "{}", resp.text());
    assert_eq!(resp.json()["code"], "GATEWAY_UNAVAILABLE");

    let ids = job_ids(&pool).await;
    assert_eq!(ids.len(), 1);
    let job = repo::get(&pool, ids[0]).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.error_code.as_deref(), Some("GATEWAY_UNAVAILABLE"));
    assert!(job.upstream_trace_id.is_none());

    let (outcome, details): (String, serde_json::Value) =
        sqlx::query_as("SELECT outcome, details FROM audit_log WHERE action = 'job.submit'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outcome, "failure");
    assert_eq!(details["errorCode"], "GATEWAY_UNAVAILABLE");
    assert_eq!(state.upload_slots.available_permits(), 4, "slot released");

    assert_not_retained(
        &tables_containing(&pool, &marker).await,
        &temp_files_containing(started, &marker),
    );
}

#[sqlx::test]
async fn gateway_rejections_fail_the_job_with_their_code(pool: PgPool) {
    let h = harness(&pool, &[("OCR_MAX_ACTIVE_JOBS_PER_PRINCIPAL", "10")]).await;
    let router = app(&h.state, user(&pool, "heidi").await);
    let cases = [
        (UploadReply::MissingTraceId, "GATEWAY_BAD_RESPONSE"),
        (UploadReply::Status(401), "GATEWAY_AUTH_FAILED"),
        (UploadReply::Status(503), "GATEWAY_UNAVAILABLE"),
    ];
    for (reply, code) in cases {
        h.fake.script(|s| s.upload.push_back(reply));
        let resp = submit(&router, "a.png", &fixture("image.png")).await;
        assert_eq!(resp.status, StatusCode::BAD_GATEWAY, "{code}");
        assert_eq!(resp.json()["code"], code);
        let latest = *job_ids(&h.pool).await.last().unwrap();
        let job = repo::get(&h.pool, latest).await.unwrap().unwrap();
        assert_eq!(job.status, JobStatus::Failed, "{code}");
        assert_eq!(job.error_code.as_deref(), Some(code));
    }
    assert_eq!(
        h.fake.calls_to(Endpoint::Upload),
        3,
        "uploads are never retried"
    );
}

#[sqlx::test]
async fn invalid_documents_never_reach_the_gateway(pool: PgPool) {
    let h = harness(&pool, &[]).await;
    let router = app(&h.state, user(&pool, "ivan").await);
    let cases = [
        (
            "pdf-21-pages.pdf",
            StatusCode::UNPROCESSABLE_ENTITY,
            "PAGE_LIMIT_EXCEEDED",
        ),
        (
            "pdf-encrypted.pdf",
            StatusCode::UNPROCESSABLE_ENTITY,
            "DOCUMENT_ENCRYPTED",
        ),
        (
            "pdf-corrupt.pdf",
            StatusCode::UNPROCESSABLE_ENTITY,
            "DOCUMENT_UNREADABLE",
        ),
        (
            "png-pixel-bomb.png",
            StatusCode::UNPROCESSABLE_ENTITY,
            "IMAGE_TOO_LARGE",
        ),
        (
            "not-a-document.pdf",
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
        ),
    ];
    for (name, status, code) in cases {
        let resp = submit(&router, name, &fixture(name)).await;
        assert_eq!(resp.status, status, "{name}");
        assert_eq!(resp.json()["code"], code, "{name}");
    }
    let details = submit(&router, "x.pdf", &fixture("pdf-21-pages.pdf"))
        .await
        .json();
    assert_eq!(
        (
            details["details"]["pages"].clone(),
            details["details"]["maxPages"].clone()
        ),
        (21.into(), 20.into())
    );
    assert_eq!(h.fake.calls_to(Endpoint::Upload), 0);
    assert!(job_ids(&h.pool).await.is_empty());
    assert_eq!(h.state.upload_slots.available_permits(), 4);
}

/// A client that hangs up mid-upload must not leave the job in `submitting`.
#[sqlx::test]
async fn client_disconnect_mid_upload_still_finishes_the_job(pool: PgPool) {
    let h = harness(&pool, &[]).await;
    h.fake.script(|s| {
        s.upload.push_back(UploadReply::Delay(
            Duration::from_millis(400),
            Box::new(UploadReply::Accept {
                project_id: 7,
                trace_id: "TRACE-SLOW".into(),
            }),
        ));
    });
    let router = app(&h.state, user(&pool, "judy").await);
    let req = multipart_post("/jobs", multipart_file("a.png", &fixture("image.png")));
    let request = tokio::spawn(router.clone().oneshot(req));
    tokio::time::sleep(Duration::from_millis(150)).await;
    request.abort(); // the connection is gone; axum drops the handler future

    let id = loop {
        if let Some(id) = job_ids(&h.pool).await.first().copied() {
            break id;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let job = repo::get(&h.pool, id).await.unwrap().unwrap();
        if job.status != JobStatus::Submitting {
            assert_eq!(job.status, JobStatus::Processing);
            assert_eq!(job.upstream_trace_id.as_deref(), Some("TRACE-SLOW"));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "job stuck in submitting"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Control for the retention checks above: planted content is found.
#[sqlx::test]
async fn retention_checks_detect_planted_content(pool: PgPool) {
    let started = SystemTime::now();
    let marker = format!("DOC-MARKER-{}", Uuid::new_v4().simple());

    sqlx::query(
        "INSERT INTO audit_log (actor_kind, action, outcome, details)
         VALUES ('system', 'job.submit', 'success', jsonb_build_object('note', $1::text))",
    )
    .bind(&marker)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("CREATE TABLE probe (b bytea)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO probe VALUES ($1)")
        .bind(marked_png(&marker))
        .execute(&pool)
        .await
        .unwrap();
    let mut found = tables_containing(&pool, &marker).await;
    found.sort();
    assert_eq!(found, ["audit_log", "probe"]);

    let planted = std::env::temp_dir().join(format!("probe-{}.bin", Uuid::new_v4()));
    std::fs::write(&planted, marked_png(&marker)).unwrap();
    let hits = temp_files_containing(started, &marker);
    std::fs::remove_file(&planted).unwrap();
    assert_eq!(hits, [planted.display().to_string()]);
}

/// Change add-handwritten-flag, spec "Handwritten flag on submission": the
/// parsed flag is stored on the job; the upload itself still sends only `file`.
#[sqlx::test]
async fn handwritten_flag_is_recorded_on_the_job(pool: PgPool) {
    let h = harness(&pool, &[]).await;
    let router = app(&h.state, user(&pool, "hana").await);
    let pdf = fixture("pdf-6-pages.pdf");

    for (flag, expected) in [(Some("true"), true), (Some("false"), false), (None, false)] {
        let body = match flag {
            Some(value) => multipart_handwritten("letter.pdf", &pdf, value),
            None => multipart_file("letter.pdf", &pdf),
        };
        let resp = send(&router, multipart_post("/jobs", body)).await;
        assert_eq!(
            resp.status,
            StatusCode::ACCEPTED,
            "{flag:?}: {}",
            resp.text()
        );
        let id: Uuid = resp.json()["id"].as_str().unwrap().parse().unwrap();
        let job = repo::get(&h.pool, id).await.unwrap().unwrap();
        assert_eq!(job.handwritten, expected, "{flag:?}");
    }
    for call in h.fake.calls() {
        if call.endpoint == Some(Endpoint::Upload) {
            assert_eq!(call.upload_fields, ["file"], "the flag is not uploaded");
        }
    }
}

/// Spec "Submission body shape": a rejected body creates no job and makes no
/// gateway call.
#[sqlx::test]
async fn bad_submission_shapes_create_nothing(pool: PgPool) {
    let h = harness(&pool, &[]).await;
    let router = app(&h.state, user(&pool, "omar").await);
    let pdf = fixture("pdf-6-pages.pdf");
    let part = |name: &str, value: &str| {
        format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n\
             {value}\r\n"
        )
        .into_bytes()
    };
    let close = format!("--{MULTIPART_BOUNDARY}--\r\n").into_bytes();
    let with_extra = |extra: Vec<u8>| {
        let mut body = multipart_handwritten("a.pdf", &pdf, "true");
        body.truncate(body.len() - close.len());
        body.extend_from_slice(&extra);
        body.extend_from_slice(&close);
        body
    };
    let cases: [(&str, Vec<u8>); 5] = [
        ("value yes", multipart_handwritten("a.pdf", &pdf, "yes")),
        ("value True", multipart_handwritten("a.pdf", &pdf, "True")),
        ("flag twice", with_extra(part("isHandWritten", "true"))),
        ("unknown email part", with_extra(part("email", "a@b.c"))),
        (
            "flag without a file",
            [part("isHandWritten", "true"), close.clone()].concat(),
        ),
    ];
    for (label, body) in cases {
        let resp = send(&router, multipart_post("/jobs", body)).await;
        assert_eq!(
            resp.status,
            StatusCode::BAD_REQUEST,
            "{label}: {}",
            resp.text()
        );
        assert_eq!(resp.json()["code"], "BAD_REQUEST", "{label}");
    }
    assert!(job_ids(&h.pool).await.is_empty());
    assert!(h.fake.calls().is_empty(), "no gateway call at all");
    assert_eq!(h.state.upload_slots.available_permits(), 4);
}
