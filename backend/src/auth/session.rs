//! Server-side sessions (design D5, user-auth spec "Secure session cookies",
//! "Session lifetime and revocation").
//!
//! The cookie carries a random 256-bit token; the database holds only its
//! SHA-256. A new token is issued at every login. A session ends at its
//! absolute expiry, after the idle timeout, on logout, or when its user is
//! disabled or changes password.

use std::time::Duration;

use axum::http::HeaderMap;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use rand::{rngs::OsRng, RngCore};
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::config::SessionConfig;

pub const COOKIE_NAME: &str = "__Host-ocr_session";

/// `last_seen_at` is refreshed at most this often, to limit writes.
const TOUCH_EVERY_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    User,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::User => "user",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(Self::Admin),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

/// An authenticated browser session.
#[derive(Debug, Clone)]
pub struct SessionUser {
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub username: String,
    pub role: Role,
    pub csrf_token: String,
}

pub struct Created {
    pub token: SecretString,
    pub csrf_token: String,
    pub expires_at: DateTime<Utc>,
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn hash_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Opens a session for `user_id` with a fresh token.
pub async fn create(
    db: &PgPool,
    cfg: &SessionConfig,
    user_id: Uuid,
    ip: Option<std::net::IpAddr>,
    user_agent: Option<&str>,
) -> Result<Created, sqlx::Error> {
    let token = random_token();
    let csrf_token = random_token();
    let ua: Option<String> = user_agent.map(|u| u.chars().take(256).collect());
    let expires_at: DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO sessions (id, token_hash, user_id, csrf_token, expires_at, ip, user_agent)
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5), $6, $7)
         RETURNING expires_at",
    )
    .bind(Uuid::now_v7())
    .bind(hash_token(&token).as_slice())
    .bind(user_id)
    .bind(&csrf_token)
    .bind(cfg.absolute_timeout.as_secs_f64())
    .bind(ip.map(ipnetwork::IpNetwork::from))
    .bind(ua)
    .fetch_one(db)
    .await?;
    Ok(Created {
        token: SecretString::from(token),
        csrf_token,
        expires_at,
    })
}

#[derive(sqlx::FromRow)]
struct Found {
    id: Uuid,
    csrf_token: String,
    user_id: Uuid,
    username: String,
    role: String,
}

/// Resolves a cookie token to a live session of an active user.
pub async fn lookup(
    db: &PgPool,
    cfg: &SessionConfig,
    token: &str,
) -> Result<Option<SessionUser>, sqlx::Error> {
    let found: Option<Found> = sqlx::query_as(
        "SELECT s.id, s.csrf_token, u.id AS user_id, u.username::text AS username, u.role
           FROM sessions s JOIN users u ON u.id = s.user_id
          WHERE s.token_hash = $1
            AND s.expires_at > now()
            AND s.last_seen_at > now() - make_interval(secs => $2)
            AND u.is_active",
    )
    .bind(hash_token(token).as_slice())
    .bind(cfg.idle_timeout.as_secs_f64())
    .fetch_optional(db)
    .await?;
    let Some(f) = found else { return Ok(None) };
    let Some(role) = Role::parse(&f.role) else {
        return Ok(None);
    };
    sqlx::query(
        "UPDATE sessions SET last_seen_at = now()
          WHERE id = $1 AND last_seen_at < now() - make_interval(secs => $2)",
    )
    .bind(f.id)
    .bind(TOUCH_EVERY_SECS as f64)
    .execute(db)
    .await?;
    Ok(Some(SessionUser {
        session_id: f.id,
        user_id: f.user_id,
        username: f.username,
        role,
        csrf_token: f.csrf_token,
    }))
}

pub async fn destroy<'e>(db: impl PgExecutor<'e>, session_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(session_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Ends every session of a user (disable, password change).
pub async fn destroy_all<'e>(db: impl PgExecutor<'e>, user_id: Uuid) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(db)
        .await?
        .rows_affected())
}

/// Deletes sessions past their absolute or idle expiry.
pub async fn purge_expired(db: &PgPool, cfg: &SessionConfig) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM sessions
          WHERE expires_at < now() OR last_seen_at < now() - make_interval(secs => $1)",
    )
    .bind(cfg.idle_timeout.as_secs_f64())
    .execute(db)
    .await?
    .rows_affected())
}

/// `Set-Cookie` value: `__Host-` prefix, `HttpOnly; Secure; SameSite=Strict; Path=/`, no `Domain`.
pub fn set_cookie(token: &SecretString) -> String {
    format!(
        "{COOKIE_NAME}={}; HttpOnly; Secure; SameSite=Strict; Path=/",
        token.expose_secret()
    )
}

pub fn clear_cookie() -> String {
    format!("{COOKIE_NAME}=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0")
}

/// The session token from a `Cookie` header, if present.
pub fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| (name == COOKIE_NAME && !value.is_empty()).then_some(value))
}

/// Idle timeout helper for tests and docs.
pub fn idle(cfg: &SessionConfig) -> Duration {
    cfg.idle_timeout
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_256_bit_and_unique() {
        let (a, b) = (random_token(), random_token());
        assert_ne!(a, b);
        assert_eq!(URL_SAFE_NO_PAD.decode(&a).unwrap().len(), 32);
        assert_ne!(hash_token(&a), hash_token(&b));
    }

    #[test]
    fn cookie_attributes() {
        let c = set_cookie(&SecretString::from("tok".to_owned()));
        assert_eq!(
            c,
            "__Host-ocr_session=tok; HttpOnly; Secure; SameSite=Strict; Path=/"
        );
        assert!(!c.contains("Domain"));
        assert!(clear_cookie().contains("Max-Age=0"));
    }

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(
            "cookie",
            "a=1; __Host-ocr_session=abc; b=2".parse().unwrap(),
        );
        assert_eq!(cookie_token(&h), Some("abc"));
        h.insert("cookie", "__Host-ocr_session=".parse().unwrap());
        assert_eq!(cookie_token(&h), None);
        h.insert(
            "cookie",
            "other=1; x__Host-ocr_session=abc".parse().unwrap(),
        );
        assert_eq!(cookie_token(&h), None);
        assert_eq!(cookie_token(&HeaderMap::new()), None);
    }
}
