//! Task 8.7: job retention purges old finished jobs and their history, never audit rows.
#![allow(clippy::unwrap_used)]

mod support;

use chrono::Utc;
use ocr_backend::{
    audit::{self, Action, Actor, Outcome, Target},
    error::ErrorCode,
    jobs::{
        repo::{self, EventSource, JobStatus, NewJob, Owner, Transition},
        service::{self, Caller},
        validation::MediaType,
    },
};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

async fn finished_job(pool: &PgPool, owner: Owner, days_ago: Option<i32>) -> Uuid {
    let id = repo::insert(
        pool,
        &NewJob {
            owner,
            filename: "old.pdf",
            media_type: MediaType::Pdf,
            size_bytes: 1,
            pages: 1,
            handwritten: false,
        },
    )
    .await
    .unwrap();
    assert!(
        repo::record_upload(pool, id, &format!("TR-{}", id.simple()), None)
            .await
            .unwrap()
    );
    if let Some(days) = days_ago {
        let done = Transition::new(JobStatus::Completed, EventSource::Sse, Utc::now());
        assert!(repo::apply_transition(pool, id, &done).await.unwrap());
        sqlx::query(
            "UPDATE jobs SET finished_at = now() - make_interval(days => $2),
                             created_at = now() - make_interval(days => $2 + 1)
              WHERE id = $1",
        )
        .bind(id)
        .bind(days)
        .execute(pool)
        .await
        .unwrap();
    }
    audit::record(
        pool,
        &Actor::System,
        Action::JobSubmit,
        Some(&Target::job(id)),
        None,
        Outcome::Success,
        json!({}),
    )
    .await
    .unwrap();
    id
}

async fn count(pool: &PgPool, sql: &str, id: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Spec "Expired job purged" and "Audit retention independent of jobs".
#[sqlx::test]
async fn job_finished_31_days_ago_is_purged_but_its_audit_stays(pool: PgPool) {
    let user = support::test_user(&pool, "alice").await;
    let owner = Owner::User(user);
    let expired = finished_job(&pool, owner, Some(31)).await;
    let recent = finished_job(&pool, owner, Some(29)).await;
    let active = finished_job(&pool, owner, None).await;
    sqlx::query("UPDATE jobs SET created_at = now() - interval '40 days' WHERE id = $1")
        .bind(active)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        count(
            &pool,
            "SELECT count(*) FROM job_events WHERE job_id = $1",
            expired
        )
        .await
            > 0
    );

    let days = support::test_config(&[]).retention.job_retention_days;
    assert_eq!(days, 30, "JOB_RETENTION_DAYS default");
    // As the runtime role, which the background task uses.
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SET ROLE ocr_app")
        .execute(&mut *conn)
        .await
        .unwrap();
    assert_eq!(repo::purge_finished(&mut *conn, days).await.unwrap(), 1);
    drop(conn);

    assert!(repo::get(&pool, expired).await.unwrap().is_none());
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM job_events WHERE job_id = $1",
            expired
        )
        .await,
        0,
        "history cascades"
    );
    assert!(repo::get(&pool, recent).await.unwrap().is_some());
    assert!(
        repo::get(&pool, active).await.unwrap().is_some(),
        "active jobs are kept"
    );
    for id in [expired, recent, active] {
        assert_eq!(
            count(
                &pool,
                "SELECT count(*) FROM audit_log WHERE target_id = $1::text",
                id
            )
            .await,
            1,
            "audit rows are untouched"
        );
    }

    // Its endpoints now answer as for a job that never existed.
    let state = support::state(pool.clone());
    let caller = Caller {
        owner,
        actor: Actor::User(user),
        source_ip: None,
    };
    let read = service::read(&state, &caller, expired).await.unwrap_err();
    assert_eq!(read.code(), ErrorCode::JobNotFound);
    let download = service::download(&state, &caller, expired, "txt")
        .await
        .unwrap_err();
    assert_eq!(download.code(), ErrorCode::JobNotFound);
}

#[sqlx::test]
async fn retention_period_comes_from_config(pool: PgPool) {
    let owner = Owner::User(support::test_user(&pool, "bob").await);
    let id = finished_job(&pool, owner, Some(8)).await;
    let days = support::test_config(&[("JOB_RETENTION_DAYS", "7")])
        .retention
        .job_retention_days;
    assert_eq!(repo::purge_finished(&pool, days).await.unwrap(), 1);
    assert!(repo::get(&pool, id).await.unwrap().is_none());
}
