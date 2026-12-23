//! Task 4.1/4.2: schema constraints and the least-privilege runtime role.
#![allow(clippy::unwrap_used)]

use sqlx::{pool::PoolConnection, PgPool, Postgres};

const INSUFFICIENT_PRIVILEGE: &str = "42501";
const CHECK_VIOLATION: &str = "23514";

/// A connection whose permission checks run as `ocr_app` (the test user is a
/// superuser, which may assume any role).
async fn as_app(pool: &PgPool) -> PoolConnection<Postgres> {
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SET ROLE ocr_app")
        .execute(&mut *conn)
        .await
        .unwrap();
    conn
}

fn sql_state(err: &sqlx::Error) -> Option<String> {
    err.as_database_error()
        .and_then(|e| e.code())
        .map(|c| c.into_owned())
}

#[sqlx::test]
async fn app_role_cannot_rewrite_audit_log(pool: PgPool) {
    let mut conn = as_app(&pool).await;
    sqlx::query(
        "INSERT INTO audit_log (actor_kind, action, outcome) VALUES ('system', 'test.write', 'success')",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(count, 1);

    for statement in [
        "UPDATE audit_log SET outcome = 'failure'",
        "DELETE FROM audit_log",
        "TRUNCATE audit_log",
    ] {
        let err = sqlx::query(statement)
            .execute(&mut *conn)
            .await
            .unwrap_err();
        assert_eq!(
            sql_state(&err).as_deref(),
            Some(INSUFFICIENT_PRIVILEGE),
            "{statement}"
        );
    }
}

#[sqlx::test]
async fn app_role_purges_old_audit_rows_through_function(pool: PgPool) {
    let mut conn = as_app(&pool).await;
    sqlx::query(
        "INSERT INTO audit_log (at, actor_kind, action, outcome) VALUES
           (now() - interval '10 days', 'system', 'test.old', 'success'),
           (now(), 'system', 'test.new', 'success')",
    )
    .execute(&mut *conn)
    .await
    .unwrap();

    let removed: i64 = sqlx::query_scalar("SELECT purge_audit_before(now() - interval '5 days')")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(removed, 1);
    let left: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    assert_eq!(left, ["test.new"]);

    // Recent history cannot be purged, even through the function.
    let err = sqlx::query("SELECT purge_audit_before(now())")
        .execute(&mut *conn)
        .await
        .unwrap_err();
    assert_eq!(sql_state(&err).as_deref(), Some("22023"));
}

#[sqlx::test]
async fn app_role_cannot_change_schema(pool: PgPool) {
    let mut conn = as_app(&pool).await;
    for statement in [
        "CREATE TABLE sneaky (id int)",
        "ALTER TABLE jobs ADD COLUMN sneaky int",
        "DROP TABLE job_events",
    ] {
        let err = sqlx::query(statement)
            .execute(&mut *conn)
            .await
            .unwrap_err();
        assert_eq!(
            sql_state(&err).as_deref(),
            Some(INSUFFICIENT_PRIVILEGE),
            "{statement}"
        );
    }
}

#[sqlx::test]
async fn job_needs_exactly_one_owner(pool: PgPool) {
    let user = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, role) VALUES ($1, 'alice', '$argon2id$x', 'user')",
    )
    .bind(user)
    .execute(&pool)
    .await
    .unwrap();

    let insert = |owner_user: Option<uuid::Uuid>| {
        sqlx::query(
            "INSERT INTO jobs (id, owner_user_id, filename, media_type, size_bytes, page_count, status)
             VALUES ($1, $2, 'scan.pdf', 'application/pdf', 10, 1, 'processing')",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(owner_user)
    };
    insert(Some(user)).execute(&pool).await.unwrap();
    let err = insert(None).execute(&pool).await.unwrap_err();
    assert_eq!(sql_state(&err).as_deref(), Some(CHECK_VIOLATION));
}

#[sqlx::test]
async fn usernames_are_case_insensitive(pool: PgPool) {
    let insert = |name: &'static str| {
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role) VALUES ($1, $2, '$argon2id$x', 'user')",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(name)
    };
    insert("Alice").execute(&pool).await.unwrap();
    let err = insert("alice").execute(&pool).await.unwrap_err();
    assert_eq!(sql_state(&err).as_deref(), Some("23505"));
}
