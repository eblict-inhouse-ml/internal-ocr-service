//! Task 8.1: job repository, status model, guarded transitions, event history.
#![allow(clippy::unwrap_used)]

use chrono::{DateTime, Duration, TimeZone, Utc};
use ocr_backend::{
    error::ErrorCode,
    gateway::Progress,
    jobs::{
        repo::{self, EventSource, JobError, JobStatus, NewJob, Owner, Transition},
        validation::MediaType,
    },
};
use sqlx::PgPool;
use uuid::Uuid;

/// Upstream event times, in order.
fn at(secs: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 4, 10, 0, 0).unwrap() + Duration::seconds(secs)
}

async fn user(pool: &PgPool, name: &str) -> Owner {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, role) VALUES ($1, $2, '$argon2id$x', 'user')",
    )
    .bind(id)
    .bind(name)
    .execute(pool)
    .await
    .unwrap();
    Owner::User(id)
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

fn new_job(owner: Owner) -> NewJob<'static> {
    NewJob {
        owner,
        filename: "নথি.pdf",
        media_type: MediaType::Pdf,
        size_bytes: 4096,
        pages: 4,
        handwritten: false,
    }
}

fn progress(processed: i64, total: i64) -> Progress {
    Progress {
        status: Some("OCR_PROCESSING".into()),
        processed_pages: Some(processed),
        total_pages: Some(total),
        ..Progress::default()
    }
}

async fn status(pool: &PgPool, id: Uuid) -> JobStatus {
    repo::get(pool, id).await.unwrap().unwrap().status
}

#[sqlx::test]
async fn insert_starts_submitting_with_a_history_entry(pool: PgPool) {
    let owner = user(&pool, "alice").await;
    let id = repo::insert(&pool, &new_job(owner)).await.unwrap();
    assert_eq!(id.get_version_num(), 7);

    let job = repo::get(&pool, id).await.unwrap().unwrap();
    assert_eq!(job.owner, owner);
    assert_eq!(job.filename, "নথি.pdf");
    assert_eq!(job.media_type, MediaType::Pdf);
    assert_eq!((job.size_bytes, job.page_count), (4096, 4));
    assert_eq!(job.status, JobStatus::Submitting);
    assert!(job.upstream_trace_id.is_none() && job.progress.is_none());
    assert!(job.last_event_at.is_none() && job.finished_at.is_none());

    let events = repo::events(&pool, id).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].status, JobStatus::Submitting);
    assert_eq!(events[0].source, EventSource::System);

    assert!(repo::get(&pool, Uuid::now_v7()).await.unwrap().is_none());
}

#[sqlx::test]
async fn client_owned_job(pool: PgPool) {
    let owner = client(&pool).await;
    let id = repo::insert(&pool, &new_job(owner)).await.unwrap();
    assert_eq!(repo::get(&pool, id).await.unwrap().unwrap().owner, owner);
}

#[sqlx::test]
async fn lifecycle_records_history_and_keeps_progress(pool: PgPool) {
    let id = repo::insert(&pool, &new_job(user(&pool, "bob").await))
        .await
        .unwrap();

    let steps = [
        Transition::new(JobStatus::Processing, EventSource::Sse, at(1))
            .with_upstream_status("PDF_PROCESSING"),
        Transition::new(JobStatus::Queued, EventSource::Sse, at(2)).with_upstream_status("QUEUED"),
        Transition::new(JobStatus::Queued, EventSource::Progress, at(3))
            .with_progress(progress(3, 10)),
    ];
    for step in &steps {
        assert!(repo::apply_transition(&pool, id, step).await.unwrap());
    }

    // Spec "Progress visible while queued".
    let job = repo::get(&pool, id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Queued);
    let p = job.progress.unwrap();
    assert_eq!((p.processed_pages, p.total_pages), (Some(3), Some(10)));
    assert_eq!(
        job.upstream_status.as_deref(),
        Some("QUEUED"),
        "kept when an event has none"
    );
    assert_eq!(job.last_event_at, Some(at(3)));

    let done = Transition::new(JobStatus::Completed, EventSource::Progress, at(4))
        .with_upstream_status("OCR_SUCCESS");
    assert!(repo::apply_transition(&pool, id, &done).await.unwrap());
    let job = repo::get(&pool, id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Completed);
    assert!(job.finished_at.is_some());
    assert_eq!(
        job.progress.unwrap().processed_pages,
        Some(3),
        "progress survives"
    );
    assert!(job.error_code.is_none());

    let events = repo::events(&pool, id).await.unwrap();
    let history: Vec<_> = events
        .iter()
        .map(|e| (e.source, e.status, e.upstream_status.as_deref()))
        .collect();
    assert_eq!(
        history,
        [
            (EventSource::System, JobStatus::Submitting, None),
            (
                EventSource::Sse,
                JobStatus::Processing,
                Some("PDF_PROCESSING")
            ),
            (EventSource::Sse, JobStatus::Queued, Some("QUEUED")),
            (EventSource::Progress, JobStatus::Queued, None),
            (
                EventSource::Progress,
                JobStatus::Completed,
                Some("OCR_SUCCESS")
            ),
        ]
    );
    assert_eq!(events[3].progress.as_ref().unwrap().total_pages, Some(10));
    assert_eq!(events[4].occurred_at, at(4));
}

/// Spec "Terminal state is final".
#[sqlx::test]
async fn late_update_cannot_change_a_completed_job(pool: PgPool) {
    let id = repo::insert(&pool, &new_job(user(&pool, "carol").await))
        .await
        .unwrap();
    let done = Transition::new(JobStatus::Completed, EventSource::Sse, at(10));
    assert!(repo::apply_transition(&pool, id, &done).await.unwrap());
    let before = repo::events(&pool, id).await.unwrap().len();

    let late = [
        Transition::new(JobStatus::Processing, EventSource::Progress, at(20)),
        Transition::new(JobStatus::Queued, EventSource::Webhook, at(10)),
        Transition::failed(
            JobError::new(ErrorCode::GatewayTimeout),
            EventSource::System,
            at(30),
        ),
        // A duplicate of the completing event.
        done.clone(),
    ];
    for t in &late {
        assert!(
            !repo::apply_transition(&pool, id, t).await.unwrap(),
            "{t:?}"
        );
    }
    let job = repo::get(&pool, id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Completed);
    assert!(job.error_code.is_none());
    assert_eq!(job.last_event_at, Some(at(10)));
    assert_eq!(repo::events(&pool, id).await.unwrap().len(), before);
}

#[sqlx::test]
async fn failed_is_final_and_keeps_its_error(pool: PgPool) {
    let id = repo::insert(&pool, &new_job(user(&pool, "dave").await))
        .await
        .unwrap();
    let fail = Transition::failed(
        JobError::new(ErrorCode::GatewayUnavailable),
        EventSource::System,
        at(1),
    );
    assert!(repo::apply_transition(&pool, id, &fail).await.unwrap());
    let ok = Transition::new(JobStatus::Completed, EventSource::Webhook, at(5));
    assert!(!repo::apply_transition(&pool, id, &ok).await.unwrap());

    let job = repo::get(&pool, id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.error_code.as_deref(), Some("GATEWAY_UNAVAILABLE"));
    assert_eq!(
        job.error_message.as_deref(),
        Some(ErrorCode::GatewayUnavailable.default_message())
    );
    assert!(job.finished_at.is_some());
}

#[sqlx::test]
async fn older_event_is_ignored_and_equal_time_applies(pool: PgPool) {
    let id = repo::insert(&pool, &new_job(user(&pool, "erin").await))
        .await
        .unwrap();
    let queued = Transition::new(JobStatus::Queued, EventSource::Sse, at(20));
    assert!(repo::apply_transition(&pool, id, &queued).await.unwrap());

    let older = Transition::new(JobStatus::Processing, EventSource::Webhook, at(19));
    assert!(!repo::apply_transition(&pool, id, &older).await.unwrap());
    assert_eq!(status(&pool, id).await, JobStatus::Queued);

    // Same second (SSE values often share a timestamp): applied.
    let same = Transition::new(JobStatus::Processing, EventSource::Progress, at(20))
        .with_progress(progress(1, 4));
    assert!(repo::apply_transition(&pool, id, &same).await.unwrap());
    assert_eq!(status(&pool, id).await, JobStatus::Processing);
    assert_eq!(repo::events(&pool, id).await.unwrap().len(), 3);
}

#[sqlx::test]
async fn unknown_job_is_not_applied(pool: PgPool) {
    let t = Transition::new(JobStatus::Completed, EventSource::Sse, at(1));
    assert!(!repo::apply_transition(&pool, Uuid::now_v7(), &t)
        .await
        .unwrap());
}

/// Racing sources: whatever the interleaving, a completion with the newest
/// timestamp wins and nothing is recorded after it.
#[sqlx::test]
async fn concurrent_sources_settle_on_the_terminal_state(pool: PgPool) {
    let id = repo::insert(&pool, &new_job(user(&pool, "frank").await))
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for i in 0..24_i64 {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            let t = if i == 12 {
                Transition::new(JobStatus::Completed, EventSource::Sse, at(100))
            } else {
                let status = if i % 2 == 0 {
                    JobStatus::Processing
                } else {
                    JobStatus::Queued
                };
                Transition::new(status, EventSource::Progress, at(i))
            };
            repo::apply_transition(&pool, id, &t).await.unwrap()
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(status(&pool, id).await, JobStatus::Completed);
    let events = repo::events(&pool, id).await.unwrap();
    assert_eq!(events.last().unwrap().status, JobStatus::Completed);
    assert_eq!(events.iter().filter(|e| e.status.is_terminal()).count(), 1);
    let times: Vec<_> = events.iter().skip(1).map(|e| e.occurred_at).collect();
    assert!(
        times.windows(2).all(|w| w[0] <= w[1]),
        "applied in time order: {times:?}"
    );
}

#[sqlx::test]
async fn repository_works_as_the_runtime_role(pool: PgPool) {
    let owner = user(&pool, "grace").await;
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SET ROLE ocr_app")
        .execute(&mut *conn)
        .await
        .unwrap();

    let id = repo::insert(&mut *conn, &new_job(owner)).await.unwrap();
    let t = Transition::new(JobStatus::Processing, EventSource::Sse, at(1));
    assert!(repo::apply_transition(&mut *conn, id, &t).await.unwrap());
    assert_eq!(
        repo::get(&mut *conn, id).await.unwrap().unwrap().status,
        JobStatus::Processing
    );
    assert_eq!(repo::events(&mut *conn, id).await.unwrap().len(), 2);
}

/// Change add-handwritten-flag, task 1.2: the flag is stored, read back, and
/// handed to the tracker with the claim.
#[sqlx::test]
async fn handwritten_flag_is_stored_read_and_claimed(pool: PgPool) {
    let owner = client(&pool).await;
    let flagged = repo::insert(
        &pool,
        &NewJob {
            handwritten: true,
            ..new_job(owner)
        },
    )
    .await
    .unwrap();
    let plain = repo::insert(&pool, &new_job(owner)).await.unwrap();

    assert!(
        repo::get(&pool, flagged)
            .await
            .unwrap()
            .unwrap()
            .handwritten
    );
    assert!(!repo::get(&pool, plain).await.unwrap().unwrap().handwritten);
    assert!(
        repo::get_owned(&pool, flagged, owner)
            .await
            .unwrap()
            .unwrap()
            .handwritten
    );
    let listed = repo::list_owned(&pool, owner, None, 10).await.unwrap();
    let flag_of = |id| listed.iter().find(|j| j.id == id).unwrap().handwritten;
    assert!(flag_of(flagged) && !flag_of(plain));

    for (id, trace) in [(flagged, "TR-HAND"), (plain, "TR-PRINT")] {
        assert!(repo::record_upload(&pool, id, trace, Some("1"))
            .await
            .unwrap());
    }
    let claimed = repo::claim(
        &pool,
        "test-instance",
        std::time::Duration::from_secs(60),
        10,
    )
    .await
    .unwrap();
    let claimed_flag = |id| claimed.iter().find(|c| c.id == id).unwrap().handwritten;
    assert!(claimed_flag(flagged));
    assert!(!claimed_flag(plain));
}
