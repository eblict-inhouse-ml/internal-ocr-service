//! Task 5.1/5.2: audit entries are written sanitized; retention purges old rows.
#![allow(clippy::unwrap_used)]

use std::net::IpAddr;

use ocr_backend::audit::{self, Action, Actor, Outcome, Target};
use serde_json::json;
use sqlx::{PgPool, Row};

#[sqlx::test]
async fn record_writes_a_sanitized_entry(pool: PgPool) {
    let job = uuid::Uuid::now_v7();
    let ip: IpAddr = "10.20.1.5".parse().unwrap();
    audit::record(
        &pool,
        &Actor::Client("oc_ABCDEFGHijklmnop".into()),
        Action::JobDownload,
        Some(&Target::job(job)),
        Some(ip),
        Outcome::Success,
        json!({ "format": "docx", "signature": "must-not-be-stored" }),
    )
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT actor_kind, actor_id, action, target_kind, target_id, host(source_ip) AS ip,
                outcome, details, at > now() - interval '1 minute' AS recent
         FROM audit_log",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("actor_kind"), "client");
    assert_eq!(row.get::<String, _>("actor_id"), "oc_ABCDEFGHijklmnop");
    assert_eq!(row.get::<String, _>("action"), "job.download");
    assert_eq!(row.get::<String, _>("target_kind"), "job");
    assert_eq!(row.get::<String, _>("target_id"), job.to_string());
    assert_eq!(row.get::<String, _>("ip"), "10.20.1.5");
    assert_eq!(row.get::<String, _>("outcome"), "success");
    assert_eq!(
        row.get::<serde_json::Value, _>("details"),
        json!({"format": "docx"})
    );
    assert!(row.get::<bool, _>("recent"));
}

#[sqlx::test]
async fn record_works_as_runtime_role(pool: PgPool) {
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SET ROLE ocr_app")
        .execute(&mut *conn)
        .await
        .unwrap();
    audit::record(
        &mut *conn,
        &Actor::Anonymous,
        Action::AuthLogin,
        Some(&Target::username("mallory")),
        None,
        Outcome::Failure,
        json!({ "password": "never stored" }),
    )
    .await
    .unwrap();
    let details: serde_json::Value = sqlx::query_scalar("SELECT details FROM audit_log")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(details, json!({}));
}

#[sqlx::test]
async fn retention_purges_old_rows_and_keeps_recent(pool: PgPool) {
    sqlx::query(
        "INSERT INTO audit_log (at, actor_kind, action, outcome) VALUES
           (now() - interval '400 days', 'system', 'test.ancient', 'success'),
           (now() - interval '366 days', 'system', 'test.expired', 'success'),
           (now() - interval '364 days', 'system', 'test.kept', 'success'),
           (now(), 'system', 'test.today', 'success')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SET ROLE ocr_app")
        .execute(&mut *conn)
        .await
        .unwrap();
    let removed = audit::purge_expired(&mut *conn, 365).await.unwrap();
    assert_eq!(removed, 2);

    let mut left: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    left.sort();
    assert_eq!(left, ["test.kept", "test.today"]);
}
