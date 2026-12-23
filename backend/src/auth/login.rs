//! Login and brute-force protection (user-auth spec "Login", "Login
//! brute-force protection").
//!
//! A failure answers the same 401 whether the username is unknown, the
//! password is wrong, or the account is disabled, and all of them pay for an
//! Argon2 verification. Per-IP attempts are limited by an in-process bucket.
//! Consecutive failures per username lock it with a doubling delay; the
//! counter for real accounts lives in the database (so it holds across
//! replicas), and unknown names get the same lock in memory so that a 429
//! does not reveal which usernames exist.

use std::{
    net::IpAddr,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

use dashmap::DashMap;
use governor::{
    clock::{Clock as _, DefaultClock},
    DefaultDirectRateLimiter, Quota, RateLimiter,
};
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;

use super::session::{self, Created, Role};
use crate::{
    app::AppState,
    audit::{self, Action, Actor, Outcome, Target},
    error::{ApiError, ApiResult, ErrorCode},
};

/// Login attempts per minute from one address.
pub const IP_ATTEMPTS_PER_MINUTE: u32 = 20;
/// First lock after `LOGIN_MAX_FAILURES` failures; doubles per further failure.
const BASE_LOCK_SECS: u64 = 30;
const MAX_LOCK_SECS: u64 = 3600;
/// Bounds on the in-memory maps.
const MAX_TRACKED: usize = 50_000;

pub fn lock_secs(failures: u32, max_failures: u32) -> u64 {
    if failures < max_failures {
        return 0;
    }
    let doublings = (failures - max_failures).min(16);
    (BASE_LOCK_SECS << doublings).min(MAX_LOCK_SECS)
}

#[derive(Default)]
pub struct LoginGuard {
    ip: DashMap<IpAddr, Arc<DefaultDirectRateLimiter>>,
    unknown: DashMap<String, (u32, Instant)>,
}

impl LoginGuard {
    fn check_ip(&self, ip: IpAddr) -> Result<(), u64> {
        if self.ip.len() > MAX_TRACKED {
            self.ip.clear();
        }
        let limiter = self
            .ip
            .entry(ip)
            .or_insert_with(|| {
                let n = NonZeroU32::new(IP_ATTEMPTS_PER_MINUTE).unwrap_or(NonZeroU32::MIN);
                Arc::new(RateLimiter::direct(Quota::per_minute(n)))
            })
            .clone();
        limiter.check().map_err(|nu| {
            nu.wait_time_from(DefaultClock::default().now())
                .as_secs()
                .saturating_add(1)
        })
    }

    fn unknown_locked(&self, name: &str) -> Option<u64> {
        let (_, until) = *self.unknown.get(name)?;
        until
            .checked_duration_since(Instant::now())
            .map(|d| d.as_secs().saturating_add(1))
    }

    fn unknown_failed(&self, name: &str, max_failures: u32) {
        if self.unknown.len() > MAX_TRACKED {
            let now = Instant::now();
            self.unknown.retain(|_, (_, until)| *until > now);
        }
        let mut entry = self
            .unknown
            .entry(name.to_lowercase())
            .or_insert((0, Instant::now()));
        entry.0 += 1;
        let secs = lock_secs(entry.0, max_failures);
        if secs > 0 {
            entry.1 = Instant::now() + Duration::from_secs(secs);
        }
    }
}

pub struct LoginRequest {
    pub username: String,
    pub password: SecretString,
}

pub struct LoggedIn {
    pub user_id: Uuid,
    pub username: String,
    pub role: Role,
    pub session: Created,
}

#[derive(sqlx::FromRow)]
struct UserRow {
    id: Uuid,
    username: String,
    password_hash: String,
    role: String,
    is_active: bool,
    locked_for: Option<f64>,
}

fn rate_limited(retry_after: u64) -> ApiError {
    ApiError::new(ErrorCode::RateLimited).with_retry_after(retry_after)
}

async fn audit_login(
    state: &AppState,
    actor: &Actor,
    target: Target,
    ip: IpAddr,
    outcome: Outcome,
    why: &str,
) {
    let written = audit::record(
        &state.db,
        actor,
        Action::AuthLogin,
        Some(&target),
        Some(ip),
        outcome,
        json!({ "reason": why }),
    )
    .await;
    if let Err(err) = written {
        tracing::error!(error = %err, "cannot write auth.login audit entry");
    }
}

pub async fn login(
    state: &AppState,
    req: LoginRequest,
    ip: IpAddr,
    user_agent: Option<&str>,
) -> ApiResult<LoggedIn> {
    let max = state.config.session.login_max_failures;
    let name: String = req.username.trim().chars().take(64).collect();
    let target = Target::username(&name);

    if let Err(wait) = state.login_guard.check_ip(ip) {
        audit_login(
            state,
            &Actor::Anonymous,
            target,
            ip,
            Outcome::Failure,
            "ip_rate_limited",
        )
        .await;
        return Err(rate_limited(wait));
    }

    let user: Option<UserRow> = sqlx::query_as(
        "SELECT id, username::text AS username, password_hash, role, is_active,
                GREATEST(EXTRACT(EPOCH FROM (locked_until - now())), 0)::float8 AS locked_for
           FROM users WHERE username = $1::citext",
    )
    .bind(&name)
    .fetch_optional(&state.db)
    .await?;

    let locked = match &user {
        Some(u) => u.locked_for.filter(|s| *s > 0.0).map(|s| s.ceil() as u64),
        None => state.login_guard.unknown_locked(&name.to_lowercase()),
    };
    if let Some(wait) = locked {
        audit_login(
            state,
            &Actor::Anonymous,
            target,
            ip,
            Outcome::Failure,
            "locked",
        )
        .await;
        return Err(rate_limited(wait));
    }

    // Always verify: against the real hash, or a dummy of the same cost.
    let passwords = state.passwords.clone();
    let stored = user.as_ref().map(|u| u.password_hash.clone());
    let password = req.password;
    let verified =
        tokio::task::spawn_blocking(move || passwords.verify(&password, stored.as_deref()))
            .await
            .map_err(|e| {
                ApiError::internal(anyhow::anyhow!("password verification task failed: {e}"))
            })?;

    let usable = user.as_ref().filter(|u| u.is_active && verified);
    let Some(u) = usable else {
        match &user {
            Some(u) => {
                sqlx::query(
                    "UPDATE users SET failed_logins = failed_logins + 1,
                        locked_until = CASE WHEN failed_logins + 1 >= $2
                            THEN now() + make_interval(secs => LEAST($4::float8, $3::float8 * power(2, LEAST(failed_logins + 1 - $2, 16))))
                            ELSE locked_until END
                      WHERE id = $1",
                )
                .bind(u.id)
                .bind(i32::try_from(max).unwrap_or(i32::MAX))
                .bind(BASE_LOCK_SECS as f64)
                .bind(MAX_LOCK_SECS as f64)
                .execute(&state.db)
                .await?;
            }
            None => state.login_guard.unknown_failed(&name, max),
        }
        audit_login(
            state,
            &Actor::Anonymous,
            target,
            ip,
            Outcome::Failure,
            "invalid_credentials",
        )
        .await;
        return Err(ApiError::new(ErrorCode::InvalidCredentials));
    };

    sqlx::query("UPDATE users SET failed_logins = 0, locked_until = NULL WHERE id = $1")
        .bind(u.id)
        .execute(&state.db)
        .await?;
    let created =
        session::create(&state.db, &state.config.session, u.id, Some(ip), user_agent).await?;
    audit_login(
        state,
        &Actor::User(u.id),
        Target::user(u.id),
        ip,
        Outcome::Success,
        "ok",
    )
    .await;
    Ok(LoggedIn {
        user_id: u.id,
        username: u.username.clone(),
        role: Role::parse(&u.role).unwrap_or(Role::User),
        session: created,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_grows_exponentially_and_is_capped() {
        assert_eq!(lock_secs(4, 5), 0);
        assert_eq!(lock_secs(5, 5), 30);
        assert_eq!(lock_secs(6, 5), 60);
        assert_eq!(lock_secs(7, 5), 120);
        assert_eq!(lock_secs(50, 5), 3600);
    }

    #[test]
    fn unknown_names_lock_like_real_ones() {
        let guard = LoginGuard::default();
        for _ in 0..4 {
            guard.unknown_failed("Ghost", 5);
        }
        assert!(guard.unknown_locked("ghost").is_none());
        guard.unknown_failed("GHOST", 5);
        assert!(guard.unknown_locked("ghost").is_some());
    }

    #[test]
    fn ip_bucket() {
        let guard = LoginGuard::default();
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        for _ in 0..IP_ATTEMPTS_PER_MINUTE {
            assert!(guard.check_ip(ip).is_ok());
        }
        assert!(guard.check_ip(ip).is_err());
        assert!(guard.check_ip("203.0.113.10".parse().unwrap()).is_ok());
    }
}
