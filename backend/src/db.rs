//! Database migrations and role setup (design D13, service-operations
//! "Database migrations").

use std::{collections::HashMap, time::Duration};

use anyhow::{bail, Context as _};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hmac::{Hmac, Mac};
use rand::RngCore;
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use sqlx::{migrate::Migrator, postgres::PgPoolOptions, PgPool, Row};
use zeroize::Zeroizing;

use crate::config::MigrateConfig;

/// Migrations embedded at build time from `backend/migrations/`.
pub static MIGRATOR: Migrator = sqlx::migrate!();

/// Name of the least-privilege runtime role created by the migrations.
pub const APP_ROLE: &str = "ocr_app";

/// The state of the schema relative to the migrations in this binary.
#[derive(Debug, PartialEq, Eq)]
pub enum MigrationStatus {
    UpToDate,
    /// Versions embedded in this binary but not applied successfully.
    Pending(Vec<i64>),
}

/// Compares applied migrations with the embedded ones. A changed checksum is
/// an error; versions applied but unknown to this binary are only logged.
pub async fn migration_status(pool: &PgPool) -> anyhow::Result<MigrationStatus> {
    let table_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(pool)
            .await
            .context("cannot read migration state")?;
    let applied: HashMap<i64, (bool, Vec<u8>)> = if table_exists {
        sqlx::query("SELECT version, success, checksum FROM _sqlx_migrations")
            .fetch_all(pool)
            .await
            .context("cannot read migration state")?
            .into_iter()
            .map(|row| {
                (
                    row.get::<i64, _>("version"),
                    (row.get("success"), row.get("checksum")),
                )
            })
            .collect()
    } else {
        HashMap::new()
    };

    let mut pending = Vec::new();
    for migration in MIGRATOR.iter() {
        match applied.get(&migration.version) {
            Some((true, checksum)) if checksum.as_slice() == migration.checksum.as_ref() => {}
            Some((true, _)) => bail!(
                "applied migration {} differs from the one in this build",
                migration.version
            ),
            _ => pending.push(migration.version),
        }
    }
    let known: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
    for version in applied.keys().filter(|v| !known.contains(v)) {
        tracing::warn!(
            version,
            "database has a migration this build does not know (newer schema?)"
        );
    }
    Ok(if pending.is_empty() {
        MigrationStatus::UpToDate
    } else {
        pending.sort_unstable();
        MigrationStatus::Pending(pending)
    })
}

/// Startup gate for `serve`: applies migrations when `auto_migrate` is set,
/// otherwise refuses to continue while any are pending.
pub async fn prepare(pool: &PgPool, auto_migrate: bool) -> anyhow::Result<()> {
    if auto_migrate {
        MIGRATOR
            .run(pool)
            .await
            .context("DB_AUTO_MIGRATE: applying migrations failed")?;
        return Ok(());
    }
    match migration_status(pool).await? {
        MigrationStatus::UpToDate => Ok(()),
        MigrationStatus::Pending(versions) => bail!(
            "{} database migration(s) are pending ({}); run `ocr-backend migrate` \
             or set DB_AUTO_MIGRATE=true",
            versions.len(),
            versions
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// What `ocr-backend migrate` did.
#[derive(Debug)]
pub struct MigrateReport {
    pub applied: usize,
    pub app_password_set: bool,
}

/// The `migrate` command: applies pending migrations as the owner role, then
/// sets the runtime role's password when one is configured.
pub async fn migrate(config: &MigrateConfig) -> anyhow::Result<MigrateReport> {
    let pool = connect_with_retry(&config.url, Duration::from_secs(60)).await?;
    let applied = match migration_status(&pool).await? {
        MigrationStatus::UpToDate => 0,
        MigrationStatus::Pending(versions) => versions.len(),
    };
    MIGRATOR
        .run(&pool)
        .await
        .context("applying migrations failed")?;
    if let Some(password) = &config.app_password {
        set_app_password(&pool, password).await?;
    }
    pool.close().await;
    Ok(MigrateReport {
        applied,
        app_password_set: config.app_password.is_some(),
    })
}

/// Waits until a lazily connected pool answers, for at most `wait`.
pub async fn wait_until_reachable(pool: &PgPool, wait: Duration) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match sqlx::query("SELECT 1").execute(pool).await {
            Ok(_) => return Ok(()),
            Err(err) if tokio::time::Instant::now() < deadline => {
                tracing::info!(error = %err, "database not reachable yet; retrying");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err).context("cannot connect to the database"),
        }
    }
}

/// Connects for a one-shot command, retrying while the database starts up.
pub async fn connect_with_retry(url: &SecretString, wait: Duration) -> anyhow::Result<PgPool> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match PgPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url.expose_secret())
            .await
        {
            Ok(pool) => return Ok(pool),
            Err(err) if tokio::time::Instant::now() < deadline => {
                tracing::info!(error = %err, "database not reachable yet; retrying");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err).context("cannot connect to the database"),
        }
    }
}

/// Sets the runtime role's password. Only a SCRAM-SHA-256 verifier is sent,
/// so the plaintext never reaches the server or its statement log.
pub async fn set_app_password(pool: &PgPool, password: &SecretString) -> anyhow::Result<()> {
    let verifier = scram_sha256_verifier(password.expose_secret(), 4096);
    // The verifier is base64, digits, '$' and ':' only; quoting is belt and braces.
    let statement = Zeroizing::new(format!(
        "ALTER ROLE {APP_ROLE} WITH LOGIN PASSWORD '{}'",
        verifier.replace('\'', "''")
    ));
    sqlx::raw_sql(statement.as_str())
        .execute(pool)
        .await
        .with_context(|| format!("cannot set the password of role {APP_ROLE}"))?;
    Ok(())
}

/// RFC 5802 / RFC 7677 verifier in PostgreSQL's
/// `SCRAM-SHA-256$<iter>:<salt>$<StoredKey>:<ServerKey>` format.
/// The password is used as-is (no SASLprep), which matches PostgreSQL for ASCII.
pub fn scram_sha256_verifier(password: &str, iterations: u32) -> String {
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    scram_sha256_verifier_with_salt(password, &salt, iterations)
}

fn scram_sha256_verifier_with_salt(password: &str, salt: &[u8], iterations: u32) -> String {
    let salted = pbkdf2_hmac_sha256(password.as_bytes(), salt, iterations);
    let client_key = hmac_sha256(salted.as_slice(), b"Client Key");
    let stored_key = Sha256::digest(client_key);
    let server_key = hmac_sha256(salted.as_slice(), b"Server Key");
    format!(
        "SCRAM-SHA-256${iterations}:{}${}:{}",
        STANDARD.encode(salt),
        STANDARD.encode(stored_key),
        STANDARD.encode(server_key)
    )
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// PBKDF2-HMAC-SHA256 with a single 32-byte output block.
fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> Zeroizing<[u8; 32]> {
    let mut block = salt.to_vec();
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &block);
    let mut out = Zeroizing::new(u);
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for (o, b) in out.iter_mut().zip(u.iter()) {
            *o ^= b;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scram_verifier_matches_rfc7677_vector() {
        // RFC 7677 section 3: password "pencil", salt W22ZaJ0SNY7soEsUEjb6gQ==, 4096 iterations.
        let salt = STANDARD.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let verifier = scram_sha256_verifier_with_salt("pencil", &salt, 4096);
        // Expected value cross-checked with Python's hashlib.pbkdf2_hmac + hmac.
        assert_eq!(
            verifier,
            "SCRAM-SHA-256$4096:W22ZaJ0SNY7soEsUEjb6gQ==$\
             WG5d8oPm3OtcPnkdi4Uo7BkeZkBFzpcXkuLmtbsT4qY=:\
             wfPLwcE6nTWhTAmQ7tl2KeoiWGPlZqQxSrmfPwDl2dU="
        );
    }

    #[test]
    fn scram_verifier_uses_fresh_salt() {
        assert_ne!(
            scram_sha256_verifier("same-password", 4096),
            scram_sha256_verifier("same-password", 4096)
        );
    }
}
