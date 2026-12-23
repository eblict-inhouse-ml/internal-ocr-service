//! Task 10.6: `ocr-backend create-admin` — password from a file or the TTY, never argv.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    process::{Command, Stdio},
};

use ocr_backend::{auth::password::Passwords, config::PasswordConfig};
use secrecy::SecretString;
use sqlx::PgPool;

const PW: &str = "bootstrap-pass-phrase-2026";

fn database_url(pool: &PgPool) -> String {
    let mut url = url::Url::parse(&std::env::var("DATABASE_URL").unwrap()).unwrap();
    url.set_path(&format!(
        "/{}",
        pool.connect_options().get_database().unwrap()
    ));
    url.to_string()
}

fn run(db_url: &str, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ocr-backend"))
        .arg("create-admin")
        .args(args)
        .env_clear()
        .env("DATABASE_URL", db_url)
        .env("ARGON2_MEMORY_KIB", "8")
        .env("ARGON2_TIME_COST", "1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn password_file(dir: &Path, content: &str) -> String {
    let path = dir.join("pw");
    std::fs::write(&path, content).unwrap();
    path.display().to_string()
}

fn verify(hash: &str, pw: &str) -> bool {
    let p = Passwords::new(&PasswordConfig {
        memory_kib: 8,
        time_cost: 1,
        parallelism: 1,
    })
    .unwrap();
    p.verify(&SecretString::from(pw.to_owned()), Some(hash))
}

#[sqlx::test]
async fn bootstraps_an_admin_on_an_empty_database(pool: PgPool) {
    let url = database_url(&pool);
    let dir = tempfile::tempdir().unwrap();
    let file = password_file(dir.path(), &format!("{PW}\n"));

    let (u, f) = (url.clone(), file.clone());
    let (code, stdout, stderr) = tokio::task::spawn_blocking(move || {
        run(&u, &["--username", "root", "--password-file", &f])
    })
    .await
    .unwrap();
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}");
    assert_eq!(stdout, "admin account \"root\" is ready\n");

    let (role, active, hash): (String, bool, String) =
        sqlx::query_as("SELECT role, is_active, password_hash FROM users WHERE username = 'root'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((role.as_str(), active), ("admin", true));
    assert!(hash.starts_with("$argon2id$"));
    assert!(
        verify(&hash, PW),
        "the trailing newline of the file is not part of the password"
    );

    // The password appeared nowhere: not in the output, not in the audit trail.
    assert!(!stdout.contains(PW) && !stderr.contains(PW));
    let audit: String = sqlx::query_scalar("SELECT string_agg(a::text, ' ') FROM audit_log a")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(audit.contains("admin.bootstrap") && !audit.contains(PW));
}

#[sqlx::test]
async fn there_is_no_password_argument(pool: PgPool) {
    let url = database_url(&pool);
    let (code, stdout, stderr) =
        tokio::task::spawn_blocking(move || run(&url, &["--username", "root", "--password", PW]))
            .await
            .unwrap();
    assert_eq!(code, Some(2), "{stdout}{stderr}");
    assert!(
        !stderr.contains(PW) || stderr.contains("unexpected argument"),
        "{stderr}"
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[sqlx::test]
async fn resets_an_existing_user_into_an_active_admin(pool: PgPool) {
    sqlx::query("INSERT INTO users (id, username, password_hash, role, is_active) VALUES ($1, 'bob', '$argon2id$old', 'user', false)")
        .bind(uuid::Uuid::now_v7()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (id, token_hash, user_id, csrf_token, expires_at) SELECT $1, $2, id, 'c', now() + interval '1 hour' FROM users")
        .bind(uuid::Uuid::now_v7()).bind(vec![0u8; 32]).execute(&pool).await.unwrap();

    let url = database_url(&pool);
    let dir = tempfile::tempdir().unwrap();
    let file = password_file(dir.path(), PW);
    let (code, _, stderr) = tokio::task::spawn_blocking(move || {
        run(&url, &["--username", "BOB", "--password-file", &file])
    })
    .await
    .unwrap();
    assert_eq!((code, stderr.as_str()), (Some(0), ""));

    let (name, role, active, hash): (String, String, bool, String) =
        sqlx::query_as("SELECT username::text, role, is_active, password_hash FROM users")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (name.as_str(), role.as_str(), active),
        ("bob", "admin", true)
    );
    assert!(verify(&hash, PW));
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sessions, 0, "old sessions end with the reset");
}

#[sqlx::test]
async fn refuses_weak_passwords_and_a_missing_terminal(pool: PgPool) {
    let url = database_url(&pool);
    let dir = tempfile::tempdir().unwrap();
    let weak = password_file(dir.path(), "password1234\n");
    let u = url.clone();
    let (code, stdout, stderr) = tokio::task::spawn_blocking(move || {
        run(&u, &["--username", "root", "--password-file", &weak])
    })
    .await
    .unwrap();
    assert_eq!(code, Some(1), "{stdout}");
    assert!(stderr.contains("too common"), "{stderr}");

    // No file and stdin is not a terminal: nothing is read from a pipe.
    let (code, _, stderr) = tokio::task::spawn_blocking(move || run(&url, &["--username", "root"]))
        .await
        .unwrap();
    assert_eq!(code, Some(1));
    assert!(stderr.contains("--password-file"), "{stderr}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}
