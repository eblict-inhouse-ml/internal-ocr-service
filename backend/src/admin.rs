//! Admin-only read models: all jobs' metadata and the audit trail
//! (ocr-jobs spec "Job ownership isolation": admins list all jobs' metadata;
//! service-operations spec "Audit trail": admins view the audit log).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    error::{ApiError, ApiResult, ErrorCode},
    jobs::repo::ListCursor,
    jobs::service::{decode_cursor, encode_cursor, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE},
};

// ---- jobs ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminJob {
    pub id: Uuid,
    pub status: String,
    pub filename: String,
    pub media_type: String,
    pub pages: i32,
    pub size_bytes: i64,
    pub error_code: Option<String>,
    pub owner: JobOwner,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobOwner {
    /// `user` or `client`.
    pub kind: &'static str,
    /// The username, or the client's public `oc_…` ID.
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JobsQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminJobPage {
    pub jobs: Vec<AdminJob>,
    pub next_cursor: Option<String>,
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    status: String,
    filename: String,
    media_type: String,
    page_count: i32,
    size_bytes: i64,
    error_code: Option<String>,
    user_name: Option<String>,
    client_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

pub async fn list_jobs(db: &PgPool, q: &JobsQuery) -> ApiResult<AdminJobPage> {
    let limit = q.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let after: Option<ListCursor> = q
        .cursor
        .as_deref()
        .map(|c| {
            decode_cursor(c)
                .ok_or_else(|| ApiError::new(ErrorCode::BadRequest).with_message("Invalid cursor."))
        })
        .transpose()?;
    if let Some(s) = &q.status {
        if crate::jobs::repo::JobStatus::parse(s).is_none() {
            return Err(ApiError::new(ErrorCode::BadRequest).with_message("Unknown status filter."));
        }
    }
    let mut rows: Vec<JobRow> = sqlx::query_as(
        "SELECT j.id, j.status, j.filename, j.media_type, j.page_count, j.size_bytes, j.error_code,
                u.username::text AS user_name, c.client_id AS client_name,
                j.created_at, j.updated_at, j.finished_at
           FROM jobs j
           LEFT JOIN users u ON u.id = j.owner_user_id
           LEFT JOIN machine_clients c ON c.id = j.owner_client_id
          WHERE ($1::text IS NULL OR j.status = $1)
            AND ($2::timestamptz IS NULL OR (j.created_at, j.id) < ($2, $3::uuid))
          ORDER BY j.created_at DESC, j.id DESC
          LIMIT $4",
    )
    .bind(q.status.as_deref())
    .bind(after.map(|c| c.created_at))
    .bind(after.map(|c| c.id))
    .bind(i64::from(limit) + 1)
    .fetch_all(db)
    .await?;
    let next_cursor = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last().map(|r| {
            encode_cursor(ListCursor {
                created_at: r.created_at,
                id: r.id,
            })
        })
    } else {
        None
    };
    let jobs = rows
        .into_iter()
        .map(|r| AdminJob {
            id: r.id,
            status: r.status,
            filename: r.filename,
            media_type: r.media_type,
            pages: r.page_count,
            size_bytes: r.size_bytes,
            error_code: r.error_code,
            owner: match (r.user_name, r.client_name) {
                (Some(name), _) => JobOwner { kind: "user", name },
                (None, Some(name)) => JobOwner {
                    kind: "client",
                    name,
                },
                (None, None) => JobOwner {
                    kind: "user",
                    name: String::new(),
                },
            },
            created_at: r.created_at,
            updated_at: r.updated_at,
            finished_at: r.finished_at,
        })
        .collect();
    Ok(AdminJobPage { jobs, next_cursor })
}

// ---- audit --------------------------------------------------------------

pub const AUDIT_DEFAULT_PAGE: u32 = 50;
pub const AUDIT_MAX_PAGE: u32 = 200;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditQuery {
    pub action: Option<String>,
    /// Matches the actor's ID (user UUID or `oc_…` client ID).
    pub actor: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub limit: Option<u32>,
    /// The `id` of the last entry of the previous page.
    pub cursor: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub action: String,
    pub target_kind: Option<String>,
    pub target_id: Option<String>,
    pub source_ip: Option<String>,
    pub outcome: String,
    pub details: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditPage {
    pub entries: Vec<AuditEntry>,
    pub next_cursor: Option<i64>,
}

pub async fn list_audit(db: &PgPool, q: &AuditQuery) -> ApiResult<AuditPage> {
    if let Some(a) = &q.action {
        if crate::audit::Action::parse(a).is_none() {
            return Err(ApiError::new(ErrorCode::BadRequest).with_message("Unknown action filter."));
        }
    }
    let limit = q
        .limit
        .unwrap_or(AUDIT_DEFAULT_PAGE)
        .clamp(1, AUDIT_MAX_PAGE);
    let mut entries: Vec<AuditEntry> = sqlx::query_as(
        "SELECT id, at, actor_kind, actor_id, action, target_kind, target_id,
                host(source_ip) AS source_ip, outcome, details
           FROM audit_log
          WHERE ($1::text IS NULL OR action = $1)
            AND ($2::text IS NULL OR actor_id = $2)
            AND ($3::timestamptz IS NULL OR at >= $3)
            AND ($4::timestamptz IS NULL OR at < $4)
            AND ($5::bigint IS NULL OR id < $5)
          ORDER BY id DESC
          LIMIT $6",
    )
    .bind(q.action.as_deref())
    .bind(q.actor.as_deref())
    .bind(q.from)
    .bind(q.to)
    .bind(q.cursor)
    .bind(i64::from(limit) + 1)
    .fetch_all(db)
    .await?;
    let next_cursor = if entries.len() > limit as usize {
        entries.truncate(limit as usize);
        entries.last().map(|e| e.id)
    } else {
        None
    };
    Ok(AuditPage {
        entries,
        next_cursor,
    })
}
