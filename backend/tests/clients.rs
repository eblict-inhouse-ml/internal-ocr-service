//! Task 9.2: machine-client service.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use ipnetwork::IpNetwork;
use ocr_backend::{
    auth::clients::{self, Admin, ClientPatch},
    config::MasterKey,
};
use secrecy::ExposeSecret as _;
use sqlx::PgPool;

async fn admin(pool: &PgPool) -> Admin {
    Admin {
        user_id: support::test_user(pool, "root").await,
        source_ip: Some("10.0.0.9".parse().unwrap()),
    }
}

fn key() -> MasterKey {
    MasterKey::from_bytes([7; 32])
}

async fn audit_actions(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM audit_log ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn create_returns_secret_once_and_stores_it_encrypted(pool: PgPool) {
    let a = admin(&pool).await;
    let issued = clients::create(&pool, &key(), &a, " billing ", &[], 60)
        .await
        .unwrap();
    let secret = issued.secret.expose_secret().to_owned();
    assert!(issued.client.client_id.starts_with("oc_") && issued.client.client_id.len() == 19);
    assert_eq!(issued.client.name, "billing");
    assert!(issued.client.is_active);

    // Later reads carry no secret.
    for json in [
        serde_json::to_string(&clients::get(&pool, issued.client.id).await.unwrap()).unwrap(),
        serde_json::to_string(&clients::list(&pool).await.unwrap()).unwrap(),
    ] {
        assert!(
            !json.contains(&secret) && !json.to_lowercase().contains("secret"),
            "{json}"
        );
    }

    // Spec "Secret encrypted at rest": no plaintext anywhere in the tables.
    for table in ["machine_clients", "machine_client_secrets", "audit_log"] {
        let hit: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM {table} t WHERE t::text LIKE $1 OR t::text LIKE $2)"
        ))
        .bind(format!("%{secret}%"))
        .bind(format!("%{}%", hex::encode(&secret)))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!hit, "plaintext secret found in {table}");
    }
    let stored = clients::active_secrets(&pool, &key(), issued.client.id)
        .await
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].expose_secret(), secret);
    assert!(
        clients::active_secrets(&pool, &MasterKey::from_bytes([8; 32]), issued.client.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(audit_actions(&pool).await, ["client.create"]);
}

#[sqlx::test]
async fn validation(pool: PgPool) {
    let a = admin(&pool).await;
    for (name, rate) in [("", 60), ("   ", 60), ("x", 0), ("bad\nname", 60)] {
        let err = clients::create(&pool, &key(), &a, name, &[], rate)
            .await
            .err()
            .unwrap();
        assert_eq!(err.status().as_u16(), 422, "{name:?} {rate}");
    }
    let long = "n".repeat(101);
    assert!(clients::create(&pool, &key(), &a, &long, &[], 1)
        .await
        .is_err());
}

#[sqlx::test]
async fn update_name_allowlist_and_rate(pool: PgPool) {
    let a = admin(&pool).await;
    let c = clients::create(&pool, &key(), &a, "old", &[], 60)
        .await
        .unwrap()
        .client;
    let net: IpNetwork = "10.20.0.0/16".parse().unwrap();
    let v = clients::update(
        &pool,
        &a,
        c.id,
        &ClientPatch {
            name: Some("new".into()),
            ip_allowlist: Some(vec![net]),
            rate_limit_per_min: Some(5),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (
            v.name.as_str(),
            v.ip_allowlist.clone(),
            v.rate_limit_per_min
        ),
        ("new", vec![net], 5)
    );
    // Partial update keeps the rest; an empty list clears the allowlist.
    let v = clients::update(
        &pool,
        &a,
        c.id,
        &ClientPatch {
            ip_allowlist: Some(vec![]),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(v.ip_allowlist.is_empty() && v.name == "new" && v.rate_limit_per_min == 5);
    assert!(
        clients::update(&pool, &a, uuid::Uuid::now_v7(), &ClientPatch::default())
            .await
            .is_err()
    );
}

/// Spec "Rotation overlap".
#[sqlx::test]
async fn rotation_keeps_the_old_secret_during_grace(pool: PgPool) {
    let a = admin(&pool).await;
    let first = clients::create(&pool, &key(), &a, "c", &[], 60)
        .await
        .unwrap();
    let second = clients::rotate(
        &pool,
        &key(),
        &a,
        first.client.id,
        Duration::from_secs(3600),
    )
    .await
    .unwrap();
    assert_ne!(first.secret.expose_secret(), second.secret.expose_secret());

    let active = clients::active_secrets(&pool, &key(), first.client.id)
        .await
        .unwrap();
    let values: Vec<_> = active
        .iter()
        .map(|s| s.expose_secret().to_owned())
        .collect();
    assert_eq!(
        values,
        [second.secret.expose_secret(), first.secret.expose_secret()],
        "new first"
    );

    // Grace over: only the new secret works.
    sqlx::query("UPDATE machine_client_secrets SET valid_until = now() - interval '1 second' WHERE valid_until IS NOT NULL")
        .execute(&pool)
        .await
        .unwrap();
    let active = clients::active_secrets(&pool, &key(), first.client.id)
        .await
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].expose_secret(), second.secret.expose_secret());

    // A second rotation retires an earlier grace secret immediately.
    let third = clients::rotate(
        &pool,
        &key(),
        &a,
        first.client.id,
        Duration::from_secs(3600),
    )
    .await
    .unwrap();
    let fourth = clients::rotate(
        &pool,
        &key(),
        &a,
        first.client.id,
        Duration::from_secs(3600),
    )
    .await
    .unwrap();
    let active = clients::active_secrets(&pool, &key(), first.client.id)
        .await
        .unwrap();
    let values: Vec<_> = active
        .iter()
        .map(|s| s.expose_secret().to_owned())
        .collect();
    assert_eq!(
        values,
        [fourth.secret.expose_secret(), third.secret.expose_secret()]
    );
    assert_eq!(
        audit_actions(&pool)
            .await
            .iter()
            .filter(|a| *a == "client.rotate")
            .count(),
        3
    );
}

#[sqlx::test]
async fn revoke_stops_everything_and_blocks_rotation(pool: PgPool) {
    let a = admin(&pool).await;
    let c = clients::create(&pool, &key(), &a, "c", &[], 60)
        .await
        .unwrap();
    clients::rotate(&pool, &key(), &a, c.client.id, Duration::from_secs(3600))
        .await
        .unwrap();
    let v = clients::revoke(&pool, &a, c.client.id).await.unwrap();
    assert!(!v.is_active && v.revoked_at.is_some());
    assert!(clients::active_secrets(&pool, &key(), c.client.id)
        .await
        .unwrap()
        .is_empty());
    let err = clients::rotate(&pool, &key(), &a, c.client.id, Duration::from_secs(1))
        .await
        .err()
        .unwrap();
    assert_eq!(err.status().as_u16(), 409);
    assert_eq!(
        audit_actions(&pool).await,
        ["client.create", "client.rotate", "client.revoke"]
    );
}

fn run_rekey(url: &str, old: &str, new: &str) -> (Option<i32>, String, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ocr-backend"))
        .arg("rekey")
        .env_clear()
        .env("DATABASE_URL", url)
        .env("APP_MASTER_KEY_OLD", old)
        .env("APP_MASTER_KEY", new)
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Master-key rotation: every secret moves, plaintexts are unchanged, and a re-run is harmless.
#[sqlx::test]
async fn rekey_moves_every_secret_to_the_new_key(pool: PgPool) {
    let (old, new) = (key(), MasterKey::from_bytes([9; 32]));
    let a = admin(&pool).await;
    let one = clients::create(&pool, &old, &a, "one", &[], 60)
        .await
        .unwrap();
    let two = clients::create(&pool, &old, &a, "two", &[], 60)
        .await
        .unwrap();
    let rotated = clients::rotate(&pool, &old, &a, one.client.id, Duration::from_secs(3600))
        .await
        .unwrap();
    clients::revoke(&pool, &a, two.client.id).await.unwrap();

    let report = clients::rekey(&pool, &old, &new).await.unwrap();
    assert_eq!(
        report,
        clients::RekeyReport {
            rekeyed: 3,
            already_current: 0
        }
    );

    let active: Vec<String> = clients::active_secrets(&pool, &new, one.client.id)
        .await
        .unwrap()
        .iter()
        .map(|s| s.expose_secret().to_owned())
        .collect();
    assert_eq!(
        active,
        [rotated.secret.expose_secret(), one.secret.expose_secret()],
        "same plaintexts, grace secret still valid"
    );
    assert!(
        clients::active_secrets(&pool, &old, one.client.id)
            .await
            .unwrap()
            .is_empty(),
        "the old key no longer opens anything"
    );
    let versions: Vec<i32> = sqlx::query_scalar("SELECT key_version FROM machine_client_secrets")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(versions, [2, 2, 2]);

    // Re-running after success changes nothing.
    let again = clients::rekey(&pool, &old, &new).await.unwrap();
    assert_eq!(
        again,
        clients::RekeyReport {
            rekeyed: 0,
            already_current: 3
        }
    );
    let audit: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_log WHERE action = 'admin.rekey'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(audit.len(), 2);
}

#[sqlx::test]
async fn rekey_with_the_wrong_old_key_changes_nothing(pool: PgPool) {
    let a = admin(&pool).await;
    clients::create(&pool, &key(), &a, "one", &[], 60)
        .await
        .unwrap();
    let before: Vec<(Vec<u8>, i32)> =
        sqlx::query_as("SELECT ciphertext, key_version FROM machine_client_secrets")
            .fetch_all(&pool)
            .await
            .unwrap();
    let err = clients::rekey(
        &pool,
        &MasterKey::from_bytes([5; 32]),
        &MasterKey::from_bytes([9; 32]),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(err.status().as_u16(), 500);
    let after: Vec<(Vec<u8>, i32)> =
        sqlx::query_as("SELECT ciphertext, key_version FROM machine_client_secrets")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(before, after);
}

#[sqlx::test]
async fn rekey_cli(pool: PgPool) {
    let a = admin(&pool).await;
    let issued = clients::create(&pool, &key(), &a, "one", &[], 60)
        .await
        .unwrap();
    let mut url = url::Url::parse(&std::env::var("DATABASE_URL").unwrap()).unwrap();
    url.set_path(&format!(
        "/{}",
        pool.connect_options().get_database().unwrap()
    ));
    let url = url.to_string();
    let b64 = |b: u8| base64_of([b; 32]);
    let (u, old, new) = (url.clone(), b64(7), b64(9));
    let (code, out, err) = tokio::task::spawn_blocking(move || run_rekey(&u, &old, &new))
        .await
        .unwrap();
    assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    assert_eq!(
        out,
        "re-encrypted 1 secret(s); 0 already under the new key\n"
    );
    let now = clients::active_secrets(&pool, &MasterKey::from_bytes([9; 32]), issued.client.id)
        .await
        .unwrap();
    assert_eq!(now[0].expose_secret(), issued.secret.expose_secret());

    // Same key twice is refused before touching the database; keys never appear in output.
    let (u2, same) = (url, b64(7));
    let (code, out, err) = tokio::task::spawn_blocking(move || run_rekey(&u2, &same, &same))
        .await
        .unwrap();
    assert_eq!(code, Some(2));
    assert!(
        err.contains("APP_MASTER_KEY") && !err.contains(&b64(7)) && out.is_empty(),
        "{err}"
    );
}

fn base64_of(bytes: [u8; 32]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode(bytes)
}
