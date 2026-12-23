//! Machine-client administration (machine-client-auth spec: credential
//! issuance, rotation and revocation, IP allowlist, audit).
//!
//! The secret is returned once, by [`create`] and [`rotate`]; every other
//! read returns [`ClientView`], which has no secret.

use std::time::Duration;

use chrono::{DateTime, Utc};
use ipnetwork::IpNetwork;
use rand::{distributions::Alphanumeric, Rng as _};
use secrecy::SecretString;
use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::secret;
use crate::{
    audit::{self, Action, Actor, Outcome, Target},
    config::MasterKey,
    error::{ApiError, ApiResult, ErrorCode},
};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientView {
    pub id: Uuid,
    /// The public identifier (`oc_…`) sent as `X-Client-Id`.
    pub client_id: String,
    pub name: String,
    pub is_active: bool,
    pub ip_allowlist: Vec<IpNetwork>,
    pub rate_limit_per_min: i32,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// A client together with the secret that is shown exactly once.
pub struct Issued {
    pub client: ClientView,
    pub secret: SecretString,
}

#[derive(Debug, Clone, Default)]
pub struct ClientPatch {
    pub name: Option<String>,
    pub ip_allowlist: Option<Vec<IpNetwork>>,
    pub rate_limit_per_min: Option<i32>,
}

/// Who performs the administration, for ownership and audit.
#[derive(Debug, Clone)]
pub struct Admin {
    pub user_id: Uuid,
    pub source_ip: Option<std::net::IpAddr>,
}

impl Admin {
    fn actor(&self) -> Actor {
        Actor::User(self.user_id)
    }
}

const SELECT_CLIENT: &str = "SELECT id, client_id, name, is_active, ip_allowlist,
    rate_limit_per_min, created_at, revoked_at FROM machine_clients";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    client_id: String,
    name: String,
    is_active: bool,
    ip_allowlist: Vec<IpNetwork>,
    rate_limit_per_min: i32,
    created_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
}

impl From<Row> for ClientView {
    fn from(r: Row) -> Self {
        Self {
            id: r.id,
            client_id: r.client_id,
            name: r.name,
            is_active: r.is_active,
            ip_allowlist: r.ip_allowlist,
            rate_limit_per_min: r.rate_limit_per_min,
            created_at: r.created_at,
            revoked_at: r.revoked_at,
        }
    }
}

fn new_client_id() -> String {
    let tail: String = rand::rngs::OsRng
        .sample_iter(Alphanumeric)
        .take(16)
        .map(char::from)
        .collect();
    format!("oc_{tail}")
}

fn validate_name(name: &str) -> ApiResult<String> {
    let name = name.trim();
    let n = name.chars().count();
    if !(1..=100).contains(&n) || name.chars().any(char::is_control) {
        return Err(ApiError::new(ErrorCode::ValidationFailed)
            .with_message("The client name must be 1-100 characters."));
    }
    Ok(name.to_owned())
}

fn validate_rate(rate: i32) -> ApiResult<i32> {
    if rate < 1 {
        return Err(ApiError::new(ErrorCode::ValidationFailed)
            .with_message("The rate limit must be at least 1 request per minute."));
    }
    Ok(rate)
}

fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound).with_message("Client not found.")
}

async fn audit_tx(
    tx: &mut sqlx::PgConnection,
    admin: &Admin,
    action: Action,
    client_id: &str,
    details: serde_json::Value,
) -> Result<(), sqlx::Error> {
    audit::record(
        tx,
        &admin.actor(),
        action,
        Some(&Target::client(client_id)),
        admin.source_ip,
        Outcome::Success,
        details,
    )
    .await
}

/// Creates a client with its first secret.
pub async fn create(
    db: &PgPool,
    key: &MasterKey,
    admin: &Admin,
    name: &str,
    ip_allowlist: &[IpNetwork],
    rate_limit_per_min: i32,
) -> ApiResult<Issued> {
    let name = validate_name(name)?;
    let rate = validate_rate(rate_limit_per_min)?;
    let (id, public_id) = (Uuid::now_v7(), new_client_id());
    let secret = secret::generate();
    let sealed = secret::seal(key, id, &secret);

    let mut tx = db.begin().await?;
    let row: Row = sqlx::query_as(
        "INSERT INTO machine_clients (id, client_id, name, ip_allowlist, rate_limit_per_min, created_by)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, client_id, name, is_active, ip_allowlist, rate_limit_per_min, created_at, revoked_at",
    )
    .bind(id)
    .bind(&public_id)
    .bind(&name)
    .bind(ip_allowlist)
    .bind(rate)
    .bind(admin.user_id)
    .fetch_one(&mut *tx)
    .await?;
    insert_secret(&mut tx, id, &sealed).await?;
    audit_tx(
        &mut tx,
        admin,
        Action::ClientCreate,
        &public_id,
        json!({ "name": name }),
    )
    .await?;
    tx.commit().await?;
    Ok(Issued {
        client: row.into(),
        secret,
    })
}

async fn insert_secret(
    tx: &mut sqlx::PgConnection,
    client: Uuid,
    sealed: &secret::Sealed,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO machine_client_secrets (id, client_fk, ciphertext, nonce, key_version)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(client)
    .bind(&sealed.ciphertext)
    .bind(sealed.nonce.as_slice())
    .bind(sealed.key_version)
    .execute(tx)
    .await?;
    Ok(())
}

pub async fn get(db: &PgPool, id: Uuid) -> ApiResult<ClientView> {
    let row: Option<Row> = sqlx::query_as(&format!("{SELECT_CLIENT} WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await?;
    row.map(Into::into).ok_or_else(not_found)
}

pub async fn list(db: &PgPool) -> ApiResult<Vec<ClientView>> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "{SELECT_CLIENT} ORDER BY created_at DESC, id DESC"
    ))
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub async fn update(
    db: &PgPool,
    admin: &Admin,
    id: Uuid,
    patch: &ClientPatch,
) -> ApiResult<ClientView> {
    let name = patch.name.as_deref().map(validate_name).transpose()?;
    let rate = patch.rate_limit_per_min.map(validate_rate).transpose()?;
    let mut tx = db.begin().await?;
    let row: Option<Row> = sqlx::query_as(
        "UPDATE machine_clients
            SET name = COALESCE($2, name),
                ip_allowlist = COALESCE($3, ip_allowlist),
                rate_limit_per_min = COALESCE($4, rate_limit_per_min),
                updated_at = now()
          WHERE id = $1
          RETURNING id, client_id, name, is_active, ip_allowlist, rate_limit_per_min, created_at, revoked_at",
    )
    .bind(id)
    .bind(name.as_deref())
    .bind(patch.ip_allowlist.as_deref())
    .bind(rate)
    .fetch_optional(&mut *tx)
    .await?;
    let row = row.ok_or_else(not_found)?;
    let changed: Vec<&str> = [
        ("name", name.is_some()),
        ("ipAllowlist", patch.ip_allowlist.is_some()),
        ("rateLimitPerMin", rate.is_some()),
    ]
    .into_iter()
    .filter_map(|(k, on)| on.then_some(k))
    .collect();
    audit_tx(
        &mut tx,
        admin,
        Action::ClientUpdate,
        &row.client_id,
        json!({ "changed": changed }),
    )
    .await?;
    tx.commit().await?;
    Ok(row.into())
}

/// Issues a new secret; the previous one stays valid for `grace`.
pub async fn rotate(
    db: &PgPool,
    key: &MasterKey,
    admin: &Admin,
    id: Uuid,
    grace: Duration,
) -> ApiResult<Issued> {
    let mut tx = db.begin().await?;
    let row: Option<Row> = sqlx::query_as(&format!("{SELECT_CLIENT} WHERE id = $1 FOR UPDATE"))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let row = row.ok_or_else(not_found)?;
    if !row.is_active {
        return Err(ApiError::new(ErrorCode::Conflict).with_message("The client is revoked."));
    }
    // An earlier grace secret is retired at once: at most two secrets are valid.
    sqlx::query(
        "UPDATE machine_client_secrets SET revoked_at = now()
          WHERE client_fk = $1 AND revoked_at IS NULL AND valid_until IS NOT NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE machine_client_secrets SET valid_until = now() + make_interval(secs => $2)
          WHERE client_fk = $1 AND revoked_at IS NULL AND valid_until IS NULL",
    )
    .bind(id)
    .bind(grace.as_secs_f64())
    .execute(&mut *tx)
    .await?;
    let secret = secret::generate();
    insert_secret(&mut tx, id, &secret::seal(key, id, &secret)).await?;
    audit_tx(
        &mut tx,
        admin,
        Action::ClientRotate,
        &row.client_id,
        json!({ "graceSeconds": grace.as_secs() }),
    )
    .await?;
    tx.commit().await?;
    Ok(Issued {
        client: row.into(),
        secret,
    })
}

/// Revokes the client: it and all its secrets stop working at once.
pub async fn revoke(db: &PgPool, admin: &Admin, id: Uuid) -> ApiResult<ClientView> {
    let mut tx = db.begin().await?;
    let row: Option<Row> = sqlx::query_as(
        "UPDATE machine_clients
            SET is_active = false, revoked_at = COALESCE(revoked_at, now()), updated_at = now()
          WHERE id = $1
          RETURNING id, client_id, name, is_active, ip_allowlist, rate_limit_per_min, created_at, revoked_at",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let row = row.ok_or_else(not_found)?;
    sqlx::query("UPDATE machine_client_secrets SET revoked_at = COALESCE(revoked_at, now()) WHERE client_fk = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit_tx(
        &mut tx,
        admin,
        Action::ClientRevoke,
        &row.client_id,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(row.into())
}

/// The secrets that may currently verify a request: the current one, then a
/// rotated-out one still inside its grace period. Decrypted for HMAC use.
pub async fn active_secrets(
    db: &PgPool,
    key: &MasterKey,
    id: Uuid,
) -> Result<Vec<SecretString>, sqlx::Error> {
    let rows: Vec<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT ciphertext, nonce FROM machine_client_secrets
          WHERE client_fk = $1 AND revoked_at IS NULL
            AND (valid_until IS NULL OR valid_until > now())
          ORDER BY valid_until IS NOT NULL, created_at DESC",
    )
    .bind(id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(ct, nonce)| match secret::open(key, id, &ct, &nonce) {
            Ok(s) => Some(s),
            Err(_) => {
                tracing::error!(client = %id, "stored client secret cannot be decrypted (wrong APP_MASTER_KEY?)");
                None
            }
        })
        .collect())
}

/// Outcome of [`rekey`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RekeyReport {
    /// Secrets moved from the old key to the new one.
    pub rekeyed: u64,
    /// Secrets already under the new key (a re-run after an earlier success).
    pub already_current: u64,
}

/// Re-encrypts every stored client secret (revoked and grace-period ones
/// included) from `old` to `new` and raises its `key_version`, in one
/// transaction: either all move or none do. A secret that `new` already opens
/// is left alone, so the command can be run again safely. A secret neither
/// key opens aborts the whole run.
pub async fn rekey(db: &PgPool, old: &MasterKey, new: &MasterKey) -> ApiResult<RekeyReport> {
    let mut tx = db.begin().await?;
    #[derive(sqlx::FromRow)]
    struct Stored {
        id: Uuid,
        client_fk: Uuid,
        ciphertext: Vec<u8>,
        nonce: Vec<u8>,
        key_version: i32,
    }
    let rows: Vec<Stored> = sqlx::query_as(
        "SELECT id, client_fk, ciphertext, nonce, key_version FROM machine_client_secrets
          ORDER BY created_at FOR UPDATE",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut report = RekeyReport {
        rekeyed: 0,
        already_current: 0,
    };
    for row in rows {
        let Stored {
            id,
            client_fk: client,
            ciphertext,
            nonce,
            key_version: version,
        } = row;
        let plain = match secret::open(old, client, &ciphertext, &nonce) {
            Ok(plain) => plain,
            Err(_) if secret::open(new, client, &ciphertext, &nonce).is_ok() => {
                report.already_current += 1;
                continue;
            }
            Err(_) => {
                return Err(ApiError::internal(anyhow::anyhow!(
                    "a stored client secret opens with neither APP_MASTER_KEY_OLD nor APP_MASTER_KEY; nothing was changed"
                )));
            }
        };
        let sealed = secret::seal(new, client, &plain);
        sqlx::query(
            "UPDATE machine_client_secrets SET ciphertext = $2, nonce = $3, key_version = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(&sealed.ciphertext)
        .bind(sealed.nonce.as_slice())
        .bind(version.saturating_add(1))
        .execute(&mut *tx)
        .await?;
        report.rekeyed += 1;
    }
    audit::record(
        &mut *tx,
        &Actor::System,
        Action::AdminRekey,
        None,
        None,
        Outcome::Success,
        json!({ "rekeyed": report.rekeyed, "alreadyCurrent": report.already_current }),
    )
    .await?;
    tx.commit().await?;
    Ok(report)
}
