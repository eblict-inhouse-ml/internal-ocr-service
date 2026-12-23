//! User administration (user-auth spec "Admin user management", "Role-based
//! authorization", "Authentication audit"). Every change is audited in the
//! same transaction; disabling a user or changing a password ends all of
//! that user's sessions; the last active admin can be neither demoted nor
//! disabled.

use std::net::IpAddr;

use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::Serialize;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{
    password::{self, Passwords},
    session::{self, Role},
};
use crate::{
    audit::{self, Action, Actor, Outcome, Target},
    error::{ApiError, ApiResult, ErrorCode},
};

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct UserView {
    pub id: Uuid,
    pub username: String,
    pub role: String,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub password_changed_at: DateTime<Utc>,
}

const COLUMNS: &str =
    "id, username::text AS username, role, is_active, created_at, password_changed_at";

/// Who performs the change.
#[derive(Debug, Clone)]
pub struct Admin {
    pub user_id: Uuid,
    pub source_ip: Option<IpAddr>,
}

fn validate_username(name: &str) -> ApiResult<String> {
    let name = name.trim();
    let ok = (1..=64).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@-".contains(c));
    if !ok {
        return Err(ApiError::new(ErrorCode::ValidationFailed)
            .with_message("The username must be 1-64 characters: letters, digits, . _ @ -"));
    }
    Ok(name.to_owned())
}

fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound).with_message("User not found.")
}

async fn hash(passwords: &std::sync::Arc<Passwords>, pw: SecretString) -> ApiResult<String> {
    let passwords = passwords.clone();
    tokio::task::spawn_blocking(move || passwords.hash(&pw))
        .await
        .map_err(|e| ApiError::internal(anyhow::anyhow!("hash task failed: {e}")))?
        .map_err(ApiError::internal)
}

async fn audit_tx(
    tx: &mut PgConnection,
    by: &Admin,
    action: Action,
    user: Uuid,
    details: serde_json::Value,
) -> Result<(), sqlx::Error> {
    audit::record(
        tx,
        &Actor::User(by.user_id),
        action,
        Some(&Target::user(user)),
        by.source_ip,
        Outcome::Success,
        details,
    )
    .await
}

fn expose(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

pub async fn list(db: &PgPool) -> ApiResult<Vec<UserView>> {
    Ok(
        sqlx::query_as(&format!("SELECT {COLUMNS} FROM users ORDER BY username"))
            .fetch_all(db)
            .await?,
    )
}

pub async fn create(
    db: &PgPool,
    passwords: &std::sync::Arc<Passwords>,
    by: &Admin,
    username: &str,
    password: &str,
    role: Role,
) -> ApiResult<UserView> {
    let username = validate_username(username)?;
    password::check_policy(password)?;
    let hashed = hash(passwords, expose(password)).await?;
    let mut tx = db.begin().await?;
    let created: Result<UserView, sqlx::Error> = sqlx::query_as(&format!(
        "INSERT INTO users (id, username, password_hash, role) VALUES ($1, $2, $3, $4) RETURNING {COLUMNS}"
    ))
    .bind(Uuid::now_v7())
    .bind(&username)
    .bind(&hashed)
    .bind(role.as_str())
    .fetch_one(&mut *tx)
    .await;
    let user = match created {
        Ok(u) => u,
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(ApiError::new(ErrorCode::Conflict).with_message("That username is taken."));
        }
        Err(e) => return Err(e.into()),
    };
    audit_tx(
        &mut tx,
        by,
        Action::UserCreate,
        user.id,
        json!({ "role": role.as_str() }),
    )
    .await?;
    tx.commit().await?;
    Ok(user)
}

/// Sets another user's password and ends their sessions.
pub async fn reset_password(
    db: &PgPool,
    passwords: &std::sync::Arc<Passwords>,
    by: &Admin,
    id: Uuid,
    password: &str,
) -> ApiResult<()> {
    password::check_policy(password)?;
    let hashed = hash(passwords, expose(password)).await?;
    let mut tx = db.begin().await?;
    let updated = set_password(&mut tx, id, &hashed).await?;
    if !updated {
        return Err(not_found());
    }
    audit_tx(&mut tx, by, Action::UserPasswordReset, id, json!({})).await?;
    tx.commit().await?;
    Ok(())
}

async fn set_password(tx: &mut PgConnection, id: Uuid, hashed: &str) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE users SET password_hash = $2, password_changed_at = now(), updated_at = now(),
                failed_logins = 0, locked_until = NULL
          WHERE id = $1",
    )
    .bind(id)
    .bind(hashed)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Ok(false);
    }
    session::destroy_all(&mut *tx, id).await?;
    Ok(true)
}

/// `POST /api/web/me/password`: needs the current password. Ends all of the
/// user's sessions, this one included.
pub async fn change_own_password(
    db: &PgPool,
    passwords: &std::sync::Arc<Passwords>,
    user_id: Uuid,
    source_ip: Option<IpAddr>,
    current: &str,
    new: &str,
) -> ApiResult<()> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1 AND is_active")
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    let verify = {
        let (passwords, stored, current) = (passwords.clone(), stored, expose(current));
        tokio::task::spawn_blocking(move || passwords.verify(&current, stored.as_deref()))
            .await
            .map_err(|e| ApiError::internal(anyhow::anyhow!("verify task failed: {e}")))?
    };
    if !verify {
        return Err(ApiError::new(ErrorCode::InvalidCredentials)
            .with_message("The current password is wrong."));
    }
    password::check_policy(new)?;
    let hashed = hash(passwords, expose(new)).await?;
    let by = Admin { user_id, source_ip };
    let mut tx = db.begin().await?;
    set_password(&mut tx, user_id, &hashed).await?;
    audit::record(
        &mut *tx,
        &Actor::User(user_id),
        Action::AuthPasswordChange,
        Some(&Target::user(user_id)),
        by.source_ip,
        Outcome::Success,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Locks the active admins and refuses a change that would leave none.
async fn guard_last_admin(tx: &mut PgConnection, target: Uuid) -> ApiResult<()> {
    let admins: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM users WHERE role = 'admin' AND is_active FOR UPDATE")
            .fetch_all(&mut *tx)
            .await?;
    if admins == [target] {
        return Err(ApiError::new(ErrorCode::LastAdmin));
    }
    Ok(())
}

async fn current(tx: &mut PgConnection, id: Uuid) -> ApiResult<UserView> {
    sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM users WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(not_found)
}

pub async fn set_role(db: &PgPool, by: &Admin, id: Uuid, role: Role) -> ApiResult<UserView> {
    let mut tx = db.begin().await?;
    let before = current(&mut tx, id).await?;
    if before.role == "admin" && before.is_active && role != Role::Admin {
        guard_last_admin(&mut tx, id).await?;
    }
    let user: UserView = sqlx::query_as(&format!(
        "UPDATE users SET role = $2, updated_at = now() WHERE id = $1 RETURNING {COLUMNS}"
    ))
    .bind(id)
    .bind(role.as_str())
    .fetch_one(&mut *tx)
    .await?;
    audit_tx(
        &mut tx,
        by,
        Action::UserRoleChange,
        id,
        json!({ "from": before.role, "to": role.as_str() }),
    )
    .await?;
    tx.commit().await?;
    Ok(user)
}

/// Disabling ends the user's sessions at once.
pub async fn set_active(db: &PgPool, by: &Admin, id: Uuid, active: bool) -> ApiResult<UserView> {
    let mut tx = db.begin().await?;
    let before = current(&mut tx, id).await?;
    if !active && before.role == "admin" && before.is_active {
        guard_last_admin(&mut tx, id).await?;
    }
    let user: UserView = sqlx::query_as(&format!(
        "UPDATE users SET is_active = $2, updated_at = now(), failed_logins = 0, locked_until = NULL
          WHERE id = $1 RETURNING {COLUMNS}"
    ))
    .bind(id)
    .bind(active)
    .fetch_one(&mut *tx)
    .await?;
    if !active {
        session::destroy_all(&mut *tx, id).await?;
    }
    let action = if active {
        Action::UserEnable
    } else {
        Action::UserDisable
    };
    audit_tx(&mut tx, by, action, id, json!({})).await?;
    tx.commit().await?;
    Ok(user)
}

/// Operator bootstrap (`create-admin`): creates the admin, or resets the
/// password of an existing user and makes it an active admin.
pub async fn bootstrap_admin(
    db: &PgPool,
    passwords: &std::sync::Arc<Passwords>,
    username: &str,
    password: &str,
) -> ApiResult<UserView> {
    let username = validate_username(username)?;
    password::check_policy(password)?;
    let hashed = hash(passwords, expose(password)).await?;
    let mut tx = db.begin().await?;
    let user: UserView = sqlx::query_as(&format!(
        "INSERT INTO users (id, username, password_hash, role) VALUES ($1, $2, $3, 'admin')
         ON CONFLICT (username) DO UPDATE
            SET password_hash = EXCLUDED.password_hash, role = 'admin', is_active = true,
                password_changed_at = now(), updated_at = now(), failed_logins = 0, locked_until = NULL
         RETURNING {COLUMNS}"
    ))
    .bind(Uuid::now_v7())
    .bind(&username)
    .bind(&hashed)
    .fetch_one(&mut *tx)
    .await?;
    session::destroy_all(&mut *tx, user.id).await?;
    audit::record(
        &mut *tx,
        &Actor::System,
        Action::AdminBootstrap,
        Some(&Target::user(user.id)),
        None,
        Outcome::Success,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(user)
}
