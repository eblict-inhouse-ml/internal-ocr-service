//! Task 8.5: job read and list — ownership in SQL, cursor pagination, no upstream IDs.
#![allow(clippy::unwrap_used)]

mod support;

use std::collections::HashSet;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use chrono::Utc;
use ocr_backend::{
    app::AppState,
    audit::Actor,
    gateway::Progress,
    jobs::{
        repo::{self, EventSource, JobStatus, NewJob, Owner, Transition},
        service::{self, Caller, ListParams},
        validation::MediaType,
        view::JobView,
    },
};
use serde_json::Value;
use sqlx::PgPool;
use support::{get as get_req, TestResponse};
use uuid::Uuid;

fn caller(owner: Owner) -> Caller {
    let actor = match owner {
        Owner::User(id) => Actor::User(id),
        Owner::Client(_) => Actor::Client("oc_ABCDEFGHijklmnop".into()),
    };
    Caller {
        owner,
        actor,
        source_ip: None,
    }
}

fn app(state: &AppState, who: Caller) -> Router {
    let reader = who.clone();
    Router::new()
        .route(
            "/jobs",
            get(
                move |State(state): State<AppState>, Query(params): Query<ListParams>| {
                    let who = who.clone();
                    async move { service::list(&state, &who, &params).await.map(Json) }
                },
            ),
        )
        .route(
            "/jobs/{id}",
            get(move |State(state): State<AppState>, Path(id): Path<Uuid>| {
                let who = reader.clone();
                async move { service::read(&state, &who, id).await.map(Json) }
            }),
        )
        .layer(axum::middleware::from_fn(
            ocr_backend::http::middleware::normalize_errors,
        ))
        .with_state(state.clone())
}

async fn client(pool: &PgPool) -> Owner {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO machine_clients (id, client_id, name, rate_limit_per_min)
         VALUES ($1, 'oc_ABCDEFGHijklmnop', 'billing', 60)",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    Owner::Client(id)
}

async fn job(pool: &PgPool, owner: Owner, name: &str) -> Uuid {
    job_flagged(pool, owner, name, false).await
}

async fn job_flagged(pool: &PgPool, owner: Owner, name: &str, handwritten: bool) -> Uuid {
    let id = repo::insert(
        pool,
        &NewJob {
            owner,
            filename: name,
            media_type: MediaType::Pdf,
            size_bytes: 1000,
            pages: 10,
            handwritten,
        },
    )
    .await
    .unwrap();
    assert!(
        repo::record_upload(pool, id, &format!("TRACE-{}", id.simple()), Some("42"))
            .await
            .unwrap()
    );
    id
}

fn assert_no_upstream_ids(job: &Value) {
    let text = job.to_string();
    for key in ["traceId", "projectId", "upstream", "lease"] {
        assert!(!text.contains(key), "{key} exposed in {text}");
    }
    assert!(!text.contains("TRACE-"), "trace value exposed in {text}");
}

async fn page(router: &Router, query: &str) -> TestResponse {
    get_req(router, &format!("/jobs{query}")).await
}

#[sqlx::test]
async fn owner_reads_their_job_without_upstream_ids(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "alice").await);
    let state = support::state(pool.clone());
    let id = job(&pool, owner, "scan.pdf").await;

    // Spec "Progress visible while queued".
    let queued = Transition::new(JobStatus::Queued, EventSource::Progress, Utc::now())
        .with_progress(Progress {
            processed_pages: Some(3),
            total_pages: Some(10),
            ..Progress::default()
        });
    assert!(repo::apply_transition(&pool, id, &queued).await.unwrap());

    let resp = get_req(&app(&state, caller(owner)), &format!("/jobs/{id}")).await;
    assert_eq!(resp.status, StatusCode::OK);
    let body = resp.json();
    assert_eq!(body["id"], id.to_string());
    assert_eq!(body["status"], "queued");
    assert_eq!(body["progress"]["processedPages"], 3);
    assert_eq!(body["progress"]["totalPages"], 10);
    assert_eq!(body["pages"], 10);
    assert_eq!(body["mediaType"], "application/pdf");
    assert!(body["createdAt"].is_string() && body["finishedAt"].is_null());
    assert_eq!(body["error"], Value::Null);
    assert_no_upstream_ids(&body);
}

/// Spec "Cross-tenant access attempt": machine client A asks for user B's job.
#[sqlx::test]
async fn other_principals_get_404(pool: PgPool) {
    let user_b = Owner::User(support::test_user(&pool, "bob").await);
    let client_a = client(&pool).await;
    let user_c = Owner::User(support::test_user(&pool, "carol").await);
    let state = support::state(pool.clone());
    let id = job(&pool, user_b, "b.pdf").await;

    for intruder in [client_a, user_c] {
        let resp = get_req(&app(&state, caller(intruder)), &format!("/jobs/{id}")).await;
        assert_eq!(resp.status, StatusCode::NOT_FOUND);
        assert_eq!(resp.json()["code"], "JOB_NOT_FOUND");
        let listed = page(&app(&state, caller(intruder)), "").await.json();
        assert_eq!(listed["jobs"], Value::Array(vec![]));
    }
    // Indistinguishable from a job that does not exist.
    let missing = get_req(
        &app(&state, caller(client_a)),
        &format!("/jobs/{}", Uuid::now_v7()),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(missing.json()["code"], "JOB_NOT_FOUND");
}

/// Spec "Paginated list": 45 jobs, page size 20.
#[sqlx::test]
async fn pagination_over_45_jobs(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "dave").await);
    let other = Owner::User(support::test_user(&pool, "erin").await);
    let state = support::state(pool.clone());
    let mut created = Vec::new();
    for i in 0..45 {
        created.push(job(&pool, owner, &format!("doc-{i:02}.pdf")).await);
        if i % 5 == 0 {
            job(&pool, other, "not-mine.pdf").await;
        }
    }
    let router = app(&state, caller(owner));

    let mut seen = Vec::new();
    let mut query = "?limit=20".to_owned();
    let mut sizes = Vec::new();
    loop {
        let resp = page(&router, &query).await;
        assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
        let json = resp.json();
        let jobs = json["jobs"].as_array().unwrap();
        sizes.push(jobs.len());
        for j in jobs {
            assert_no_upstream_ids(j);
            seen.push(j["id"].as_str().unwrap().parse::<Uuid>().unwrap());
        }
        match json["nextCursor"].as_str() {
            Some(cursor) => query = format!("?limit=20&cursor={cursor}"),
            None => break,
        }
    }
    assert_eq!(sizes, [20, 20, 5]);
    created.reverse();
    assert_eq!(seen, created, "newest first, each job exactly once");
    assert_eq!(seen.iter().collect::<HashSet<_>>().len(), 45);
}

#[sqlx::test]
async fn page_size_is_capped_and_defaults_to_20(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "frank").await);
    let state = support::state(pool.clone());
    for i in 0..105 {
        job(&pool, owner, &format!("{i}.pdf")).await;
    }
    let router = app(&state, caller(owner));
    let count = |v: &Value| v["jobs"].as_array().unwrap().len();

    assert_eq!(count(&page(&router, "").await.json()), 20);
    let capped = page(&router, "?limit=500").await.json();
    assert_eq!(count(&capped), 100);
    assert!(capped["nextCursor"].is_string());
    assert_eq!(count(&page(&router, "?limit=0").await.json()), 1);
}

#[sqlx::test]
async fn bad_cursor_or_limit_is_400(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "grace").await);
    let router = app(&support::state(pool.clone()), caller(owner));
    for query in ["?cursor=not-a-cursor", "?limit=abc", "?limit=-1"] {
        let resp = page(&router, query).await;
        assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(resp.json()["code"], "BAD_REQUEST", "{query}");
    }
}

#[test]
fn job_view_has_no_upstream_fields() {
    let fields: Vec<_> = serde_json::to_value(JobView {
        id: Uuid::nil(),
        status: JobStatus::Completed,
        filename: "a".into(),
        media_type: "application/pdf",
        pages: 1,
        size_bytes: 1,
        is_hand_written: false,
        progress: None,
        error: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        finished_at: None,
    })
    .unwrap()
    .as_object()
    .unwrap()
    .keys()
    .cloned()
    .collect();
    assert_eq!(
        fields,
        [
            "createdAt",
            "error",
            "filename",
            "finishedAt",
            "id",
            "isHandWritten",
            "mediaType",
            "pages",
            "progress",
            "sizeBytes",
            "status",
            "updatedAt"
        ]
    );
}

/// Change add-handwritten-flag, spec "Handwritten flag in the job view": read
/// and list show the recorded flag.
#[sqlx::test]
async fn read_and_list_show_the_handwritten_flag(pool: PgPool) {
    let owner = client(&pool).await;
    let state = support::state(pool.clone());
    let router = app(&state, caller(owner));
    let flagged = job_flagged(&pool, owner, "hand.pdf", true).await;
    let plain = job(&pool, owner, "print.pdf").await;

    for (id, expected) in [(flagged, true), (plain, false)] {
        let body = get_req(&router, &format!("/jobs/{id}")).await.json();
        assert_eq!(body["isHandWritten"], expected, "{body}");
    }
    let listed = page(&router, "").await.json();
    let flag_of = |id: Uuid| {
        listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id.to_string())
            .unwrap()["isHandWritten"]
            .clone()
    };
    assert_eq!(flag_of(flagged), true);
    assert_eq!(flag_of(plain), false);
}

/// Spec scenario "Job from before the change": a row written without the
/// column (as the old code did) reads `isHandWritten: false`.
#[sqlx::test]
async fn job_from_before_the_flag_reads_false(pool: PgPool) {
    let owner = client(&pool).await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs (id, owner_client_id, filename, media_type, size_bytes, page_count, status)
         VALUES ($1, $2, 'old.pdf', 'application/pdf', 10, 1, 'processing')",
    )
    .bind(id)
    .bind(owner.client_id())
    .execute(&pool)
    .await
    .unwrap();
    let router = app(&support::state(pool.clone()), caller(owner));
    let body = get_req(&router, &format!("/jobs/{id}")).await.json();
    assert_eq!(body["isHandWritten"], false, "{body}");
}
