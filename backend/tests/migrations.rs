//! Task 4.3: the startup migration gate and the `migrate` command.
#![allow(clippy::unwrap_used)]

use ocr_backend::db::{self, MigrationStatus};
use secrecy::SecretString;
use sqlx::{postgres::PgConnectOptions, ConnectOptions, PgPool};

#[sqlx::test(migrations = false)]
async fn pending_migrations_refuse_to_serve(pool: PgPool) {
    let status = db::migration_status(&pool).await.unwrap();
    let MigrationStatus::Pending(versions) = status else {
        panic!("a fresh database must have pending migrations");
    };
    assert_eq!(versions.len(), db::MIGRATOR.iter().count());

    let err = db::prepare(&pool, false).await.unwrap_err().to_string();
    assert!(err.contains("pending"), "{err}");
    assert!(err.contains("ocr-backend migrate"), "{err}");
}

#[sqlx::test(migrations = false)]
async fn auto_migrate_applies_then_serves(pool: PgPool) {
    db::prepare(&pool, true).await.unwrap();
    assert_eq!(
        db::migration_status(&pool).await.unwrap(),
        MigrationStatus::UpToDate
    );
    db::prepare(&pool, false).await.unwrap();
}

#[sqlx::test]
async fn app_role_can_read_migration_state(pool: PgPool) {
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("SET ROLE ocr_app")
        .execute(&mut *conn)
        .await
        .unwrap();
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(applied, i64::try_from(db::MIGRATOR.iter().count()).unwrap());
}

/// The verifier we compute must let PostgreSQL authenticate the role over SCRAM.
#[sqlx::test]
async fn app_password_set_as_scram_verifier_authenticates(pool: PgPool) {
    // ocr_app is cluster-wide; this is the only test that sets its password.
    let password = SecretString::from("test-only-app-password-0001".to_owned());
    db::set_app_password(&pool, &password).await.unwrap();

    let stored: Option<String> =
        sqlx::query_scalar("SELECT rolpassword FROM pg_authid WHERE rolname = 'ocr_app'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let stored = stored.unwrap();
    assert!(stored.starts_with("SCRAM-SHA-256$4096:"), "{stored}");
    assert!(!stored.contains("test-only-app-password"));

    let options: PgConnectOptions = (*pool.connect_options())
        .clone()
        .username("ocr_app")
        .password("test-only-app-password-0001");
    let mut conn = options.connect().await.unwrap();
    let one: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(one, 1);

    let wrong = (*pool.connect_options())
        .clone()
        .username("ocr_app")
        .password("wrong-password");
    assert!(wrong.connect().await.is_err());
}
