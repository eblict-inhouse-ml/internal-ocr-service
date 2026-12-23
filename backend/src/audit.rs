//! Append-only audit trail (service-operations spec, "Audit trail").
//!
//! The runtime role may only INSERT and SELECT on `audit_log`; old rows are
//! removed solely through `purge_audit_before` by the retention task.

use std::net::IpAddr;

use ipnetwork::IpNetwork;
use serde_json::{Map, Value};
use sqlx::PgExecutor;
use uuid::Uuid;

/// Who performed the action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    User(Uuid),
    /// A machine client, by its public client ID (`oc_…`).
    Client(String),
    /// The service itself (background tasks, operator CLI).
    System,
    /// An unauthenticated caller (e.g. a failed login).
    Anonymous,
}

impl Actor {
    fn kind(&self) -> &'static str {
        match self {
            Self::User(_) => "user",
            Self::Client(_) => "client",
            Self::System => "system",
            Self::Anonymous => "anonymous",
        }
    }

    fn id(&self) -> Option<String> {
        match self {
            Self::User(id) => Some(id.to_string()),
            Self::Client(client_id) => Some(client_id.clone()),
            Self::System | Self::Anonymous => None,
        }
    }
}

macro_rules! actions {
    ($( $variant:ident => $name:literal ),+ $(,)?) => {
        /// The fixed set of audited actions.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Action { $($variant),+ }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }

            pub fn parse(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

actions! {
    AuthLogin => "auth.login",
    AuthLogout => "auth.logout",
    AuthPasswordChange => "auth.password_change",
    AdminBootstrap => "admin.bootstrap",
    AdminRekey => "admin.rekey",
    UserCreate => "user.create",
    UserPasswordReset => "user.password_reset",
    UserRoleChange => "user.role_change",
    UserDisable => "user.disable",
    UserEnable => "user.enable",
    ClientCreate => "client.create",
    ClientUpdate => "client.update",
    ClientRotate => "client.rotate",
    ClientRevoke => "client.revoke",
    JobSubmit => "job.submit",
    JobDownload => "job.download",
}

/// What the action was performed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: &'static str,
    pub id: String,
}

impl Target {
    pub fn user(id: Uuid) -> Self {
        Self {
            kind: "user",
            id: id.to_string(),
        }
    }

    /// A username as submitted (e.g. on a failed login), truncated.
    pub fn username(name: &str) -> Self {
        Self {
            kind: "username",
            id: name.chars().take(64).collect(),
        }
    }

    pub fn client(client_id: &str) -> Self {
        Self {
            kind: "client",
            id: client_id.to_owned(),
        }
    }

    pub fn job(id: Uuid) -> Self {
        Self {
            kind: "job",
            id: id.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Failure,
}

impl Outcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
        }
    }
}

/// Key fragments that mark a details field as sensitive. Keys are compared
/// lowercased with `_` and `-` removed, so `api_key`, `X-Signature`, and
/// `newPassword` all match.
const SENSITIVE_KEY_PARTS: &[&str] = &[
    "password",
    "passwd",
    "token",
    "secret",
    "signature",
    "cookie",
    "authorization",
    "apikey",
];
const MAX_STRING_CHARS: usize = 256;
const MAX_DEPTH: usize = 4;

fn is_sensitive_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect();
    SENSITIVE_KEY_PARTS
        .iter()
        .any(|part| normalized.contains(part))
}

/// Removes sensitive keys at any depth, truncates long strings, and caps nesting.
pub fn sanitize_details(value: Value) -> Value {
    sanitize_at(value, 0)
}

fn sanitize_at(value: Value, depth: usize) -> Value {
    match value {
        Value::Object(map) if depth >= MAX_DEPTH => {
            Value::String(format!("[{} fields omitted]", map.len()))
        }
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, _)| !is_sensitive_key(key))
                .map(|(key, v)| (key, sanitize_at(v, depth + 1)))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(items) if depth >= MAX_DEPTH => {
            Value::String(format!("[{} items omitted]", items.len()))
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| sanitize_at(v, depth + 1))
                .collect(),
        ),
        Value::String(s) if s.chars().count() > MAX_STRING_CHARS => {
            Value::String(s.chars().take(MAX_STRING_CHARS).collect::<String>() + "…")
        }
        other => other,
    }
}

/// Appends one audit entry. `details` is sanitized before it is stored.
pub async fn record<'e>(
    db: impl PgExecutor<'e>,
    actor: &Actor,
    action: Action,
    target: Option<&Target>,
    source_ip: Option<IpAddr>,
    outcome: Outcome,
    details: Value,
) -> Result<(), sqlx::Error> {
    let details = match sanitize_details(details) {
        Value::Null => Value::Object(Map::new()),
        obj @ Value::Object(_) => obj,
        other => serde_json::json!({ "value": other }),
    };
    sqlx::query!(
        "INSERT INTO audit_log
            (actor_kind, actor_id, action, target_kind, target_id, source_ip, outcome, details)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        actor.kind(),
        actor.id(),
        action.as_str(),
        target.map(|t| t.kind),
        target.map(|t| t.id.as_str()),
        source_ip.map(IpNetwork::from),
        outcome.as_str(),
        details,
    )
    .execute(db)
    .await?;
    tracing::info!(
        action = action.as_str(),
        outcome = outcome.as_str(),
        actor = actor.kind(),
        "audit"
    );
    Ok(())
}

/// Deletes audit rows older than `retention_days` through the purge function.
pub async fn purge_expired<'e>(
    db: impl PgExecutor<'e>,
    retention_days: u32,
) -> Result<i64, sqlx::Error> {
    let days = i32::try_from(retention_days).unwrap_or(i32::MAX);
    let removed = sqlx::query_scalar!(
        r#"SELECT purge_audit_before(now() - make_interval(days => $1)) AS "removed!""#,
        days
    )
    .fetch_one(db)
    .await?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sanitizer_drops_sensitive_keys_at_any_depth() {
        let input = json!({
            "username": "alice",
            "password": "hunter2hunter2",
            "newPassword": "x",
            "api_key": "k",
            "X-Signature": "s",
            "csrf_token": "t",
            "client_secret": "c",
            "nested": { "Session-Token": "t2", "format": "docx" },
            "list": [{ "secret": 1, "pages": 3 }],
        });
        let out = sanitize_details(input);
        assert_eq!(
            out,
            json!({
                "username": "alice",
                "nested": { "format": "docx" },
                "list": [{ "pages": 3 }],
            })
        );
    }

    #[test]
    fn sanitizer_truncates_and_caps_depth() {
        let long = "ক".repeat(1000);
        let out = sanitize_details(json!({ "note": long, "a": {"b": {"c": {"d": {"e": 1}}}} }));
        assert_eq!(
            out["note"].as_str().unwrap().chars().count(),
            MAX_STRING_CHARS + 1
        );
        assert_eq!(out["a"]["b"]["c"]["d"], json!("[1 fields omitted]"));
    }

    #[test]
    fn actions_round_trip() {
        for action in Action::ALL {
            assert_eq!(Action::parse(action.as_str()), Some(*action));
        }
        assert_eq!(Action::parse("client.revoke"), Some(Action::ClientRevoke));
        assert_eq!(Action::parse("nope"), None);
    }
}
