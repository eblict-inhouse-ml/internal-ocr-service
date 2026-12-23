//! Job persistence: the status model, guarded transitions, and event history
//! (design D7 "Guarded transitions", D13; ocr-jobs spec "Job status model").
//!
//! Every status change goes through [`apply_transition`], whose single
//! statement only updates a job that is not terminal and whose last applied
//! event is not newer than the incoming one. SSE, progress polling, and
//! webhooks can therefore race freely: terminal states stay final and a late,
//! older event never overwrites a newer one. Applied changes are appended to
//! `job_events` and announced with `pg_notify` in the same statement, so the
//! notice goes out only on commit (see [`super::fanout`]).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use super::validation::MediaType;
use crate::{error::ErrorCode, gateway::Progress};

/// A job's lifecycle status. `completed` and `failed` are terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Submitting,
    Processing,
    Queued,
    Completed,
    Failed,
}

impl JobStatus {
    pub const ALL: [Self; 5] = [
        Self::Submitting,
        Self::Processing,
        Self::Queued,
        Self::Completed,
        Self::Failed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submitting => "submitting",
            Self::Processing => "processing",
            Self::Queued => "queued",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == s)
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed)
    }
}

/// Where a status change came from (`job_events.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventSource {
    Sse,
    Progress,
    Webhook,
    /// The service itself: submission, tracking timeout, recovery.
    System,
}

impl EventSource {
    pub const ALL: [Self; 4] = [Self::Sse, Self::Progress, Self::Webhook, Self::System];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sse => "sse",
            Self::Progress => "progress",
            Self::Webhook => "webhook",
            Self::System => "system",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.as_str() == s)
    }
}

/// Who owns a job: exactly one of a user or a machine client (by their
/// internal row IDs, not the public `oc_…` client ID).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Owner {
    User(Uuid),
    Client(Uuid),
}

impl Owner {
    pub const fn user_id(self) -> Option<Uuid> {
        match self {
            Self::User(id) => Some(id),
            Self::Client(_) => None,
        }
    }

    pub const fn client_id(self) -> Option<Uuid> {
        match self {
            Self::Client(id) => Some(id),
            Self::User(_) => None,
        }
    }

    fn from_columns(user: Option<Uuid>, client: Option<Uuid>) -> Option<Self> {
        match (user, client) {
            (Some(id), None) => Some(Self::User(id)),
            (None, Some(id)) => Some(Self::Client(id)),
            _ => None,
        }
    }
}

/// The metadata stored for a new submission. Document bytes are never stored.
#[derive(Debug, Clone, Copy)]
pub struct NewJob<'a> {
    pub owner: Owner,
    /// Already sanitized ([`crate::jobs::upload::sanitize_filename`]).
    pub filename: &'a str,
    pub media_type: MediaType,
    pub size_bytes: u64,
    pub pages: u32,
    /// The submission's `isHandWritten` flag; sent upstream on the SSE status call.
    pub handwritten: bool,
}

/// A job row. Upstream identifiers are internal and must never be returned
/// to clients (ocr-jobs spec "Job ownership isolation").
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: Uuid,
    pub owner: Owner,
    pub filename: String,
    pub media_type: MediaType,
    pub size_bytes: i64,
    pub page_count: i32,
    pub status: JobStatus,
    /// Set from the submission's `isHandWritten` part; never changes.
    pub handwritten: bool,
    pub upstream_trace_id: Option<String>,
    pub upstream_project_id: Option<String>,
    pub upstream_status: Option<String>,
    pub progress: Option<Progress>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub last_event_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// Why a job failed, as shown to its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobError {
    pub code: ErrorCode,
    pub message: String,
}

impl JobError {
    /// The code with its standard message.
    pub fn new(code: ErrorCode) -> Self {
        Self {
            code,
            message: code.default_message().to_owned(),
        }
    }
}

/// A status change to apply to a job.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    pub status: JobStatus,
    pub source: EventSource,
    /// The raw upstream value, kept verbatim (e.g. `OCR_PROCESSING`).
    pub upstream_status: Option<String>,
    /// Replaces the stored progress; `None` keeps what is stored.
    pub progress: Option<Progress>,
    /// Set when `status` is `failed`.
    pub error: Option<JobError>,
    /// When the change happened upstream; the ordering key.
    pub occurred_at: DateTime<Utc>,
}

impl Transition {
    pub fn new(status: JobStatus, source: EventSource, occurred_at: DateTime<Utc>) -> Self {
        Self {
            status,
            source,
            upstream_status: None,
            progress: None,
            error: None,
            occurred_at,
        }
    }

    pub fn failed(error: JobError, source: EventSource, occurred_at: DateTime<Utc>) -> Self {
        Self {
            error: Some(error),
            ..Self::new(JobStatus::Failed, source, occurred_at)
        }
    }

    pub fn with_upstream_status(mut self, upstream: impl Into<String>) -> Self {
        self.upstream_status = Some(upstream.into());
        self
    }

    pub fn with_progress(mut self, progress: Progress) -> Self {
        self.progress = Some(progress);
        self
    }
}

/// One entry of a job's status history.
#[derive(Debug, Clone, PartialEq)]
pub struct JobEvent {
    pub source: EventSource,
    pub upstream_status: Option<String>,
    pub status: JobStatus,
    pub progress: Option<Progress>,
    pub occurred_at: DateTime<Utc>,
    pub recorded_at: DateTime<Utc>,
}

/// Inserts a job in `submitting` with its first history entry; returns its ID (UUID v7).
pub async fn insert<'e>(db: impl PgExecutor<'e>, job: &NewJob<'_>) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query!(
        "WITH job AS (
            INSERT INTO jobs (id, owner_user_id, owner_client_id, filename, media_type,
                              size_bytes, page_count, status, handwritten)
            VALUES ($1, $2, $3, $4, $5, $6, $7, 'submitting', $8)
            RETURNING id, created_at
         )
         INSERT INTO job_events (job_id, source, status, occurred_at)
         SELECT id, 'system', 'submitting', created_at FROM job",
        id,
        job.owner.user_id(),
        job.owner.client_id(),
        job.filename,
        job.media_type.mime(),
        i64::try_from(job.size_bytes).unwrap_or(i64::MAX),
        i32::try_from(job.pages).unwrap_or(i32::MAX),
        job.handwritten,
    )
    .execute(db)
    .await?;
    Ok(id)
}

/// Inserts like [`insert`] unless `job.owner` already has `max_active`
/// non-terminal jobs; returns `None` in that case. The count and the insert
/// run in one transaction under a per-owner advisory lock, so concurrent
/// submissions (on any replica) cannot both slip under the cap.
pub async fn insert_capped(
    pool: &PgPool,
    job: &NewJob<'_>,
    max_active: u32,
) -> Result<Option<Uuid>, sqlx::Error> {
    let owner_key = job.owner.user_id().or(job.owner.client_id());
    let mut tx = pool.begin().await?;
    // The lock function returns `void`; calling it in FROM yields a typed row.
    sqlx::query_scalar!(
        r#"SELECT 1 AS "locked!" FROM pg_advisory_xact_lock(hashtextextended($1::uuid::text, 0))"#,
        owner_key
    )
    .fetch_one(&mut *tx)
    .await?;
    let active = sqlx::query_scalar!(
        r#"SELECT count(*) AS "active!" FROM jobs
            WHERE (owner_user_id = $1 OR owner_client_id = $2)
              AND status IN ('submitting', 'processing', 'queued')"#,
        job.owner.user_id(),
        job.owner.client_id(),
    )
    .fetch_one(&mut *tx)
    .await?;
    if active >= i64::from(max_active) {
        return Ok(None);
    }
    let id = insert(&mut *tx, job).await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// Stores the gateway's identifiers for an uploaded job and moves it from
/// `submitting` to `processing`. Returns `false` if the job was not submitting.
pub async fn record_upload<'e>(
    db: impl PgExecutor<'e>,
    id: Uuid,
    trace_id: &str,
    project_id: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let updated = sqlx::query_scalar!(
        "WITH updated AS (
            UPDATE jobs
               SET status = 'processing', upstream_trace_id = $2, upstream_project_id = $3,
                   updated_at = now()
             WHERE id = $1 AND status = 'submitting'
            RETURNING id
         )
         , recorded AS (
            INSERT INTO job_events (job_id, source, status, occurred_at)
            SELECT id, 'system', 'processing', now() FROM updated
            RETURNING job_id
         )
         SELECT job_id FROM recorded, LATERAL pg_notify('job_updates', job_id::text)",
        id,
        trace_id,
        project_id,
    )
    .fetch_optional(db)
    .await?;
    Ok(updated.is_some())
}

/// The `jobs` columns as stored; [`Job`] is the checked form.
struct JobRow {
    id: Uuid,
    owner_user_id: Option<Uuid>,
    owner_client_id: Option<Uuid>,
    filename: String,
    media_type: String,
    size_bytes: i64,
    page_count: i32,
    status: String,
    handwritten: bool,
    upstream_trace_id: Option<String>,
    upstream_project_id: Option<String>,
    upstream_status: Option<String>,
    progress: Option<Value>,
    error_code: Option<String>,
    error_message: Option<String>,
    last_event_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

impl TryFrom<JobRow> for Job {
    type Error = sqlx::Error;

    fn try_from(r: JobRow) -> Result<Self, Self::Error> {
        Ok(Job {
            id: r.id,
            owner: Owner::from_columns(r.owner_user_id, r.owner_client_id)
                .ok_or_else(|| decode_error("jobs.owner_*", "exactly one owner"))?,
            filename: r.filename,
            media_type: MediaType::from_mime(&r.media_type)
                .ok_or_else(|| decode_error("jobs.media_type", &r.media_type))?,
            size_bytes: r.size_bytes,
            page_count: r.page_count,
            status: parse_status(&r.status)?,
            handwritten: r.handwritten,
            upstream_trace_id: r.upstream_trace_id,
            upstream_project_id: r.upstream_project_id,
            upstream_status: r.upstream_status,
            progress: r.progress.and_then(progress_from_json),
            error_code: r.error_code,
            error_message: r.error_message,
            last_event_at: r.last_event_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
            finished_at: r.finished_at,
        })
    }
}

/// Reads a job by ID, regardless of owner (internal use: tracker, processors).
pub async fn get<'e>(db: impl PgExecutor<'e>, id: Uuid) -> Result<Option<Job>, sqlx::Error> {
    sqlx::query_as!(
        JobRow,
        "SELECT id, owner_user_id, owner_client_id, filename, media_type, size_bytes,
                page_count, status, handwritten, upstream_trace_id, upstream_project_id,
                upstream_status,
                progress, error_code, error_message, last_event_at, created_at, updated_at,
                finished_at
         FROM jobs WHERE id = $1",
        id
    )
    .fetch_optional(db)
    .await?
    .map(Job::try_from)
    .transpose()
}

/// Reads a job only if `owner` owns it; anyone else gets `None`, exactly as
/// for a job that does not exist (ocr-jobs spec "Job ownership isolation").
pub async fn get_owned<'e>(
    db: impl PgExecutor<'e>,
    id: Uuid,
    owner: Owner,
) -> Result<Option<Job>, sqlx::Error> {
    sqlx::query_as!(
        JobRow,
        "SELECT id, owner_user_id, owner_client_id, filename, media_type, size_bytes,
                page_count, status, handwritten, upstream_trace_id, upstream_project_id,
                upstream_status,
                progress, error_code, error_message, last_event_at, created_at, updated_at,
                finished_at
         FROM jobs WHERE id = $1 AND (owner_user_id = $2 OR owner_client_id = $3)",
        id,
        owner.user_id(),
        owner.client_id(),
    )
    .fetch_optional(db)
    .await?
    .map(Job::try_from)
    .transpose()
}

/// Applies `t` to job `id` if the guard allows it, and records it in the
/// history. Returns `false` when the change was ignored: the job is terminal,
/// the job's last applied event is newer than `t.occurred_at`, or no such job.
pub async fn apply_transition<'e>(
    db: impl PgExecutor<'e>,
    id: Uuid,
    t: &Transition,
) -> Result<bool, sqlx::Error> {
    let progress = t.progress.as_ref().map(progress_to_json).transpose()?;
    let applied = sqlx::query_scalar!(
        "WITH updated AS (
            UPDATE jobs
               SET status = $2,
                   upstream_status = COALESCE($3, upstream_status),
                   progress = COALESCE($4, progress),
                   error_code = $5,
                   error_message = $6,
                   last_event_at = $7,
                   updated_at = now(),
                   finished_at = CASE WHEN $2 IN ('completed', 'failed') THEN now() END
             WHERE id = $1
               AND status NOT IN ('completed', 'failed')
               AND (last_event_at IS NULL OR last_event_at <= $7)
            RETURNING id
         )
         , recorded AS (
            INSERT INTO job_events (job_id, source, upstream_status, status, progress, occurred_at)
            SELECT id, $8, $3, $2, $4, $7 FROM updated
            RETURNING job_id
         )
         SELECT job_id FROM recorded, LATERAL pg_notify('job_updates', job_id::text)",
        id,
        t.status.as_str(),
        t.upstream_status.as_deref(),
        progress,
        t.error.as_ref().map(|e| e.code.as_str()),
        t.error.as_ref().map(|e| e.message.as_str()),
        t.occurred_at,
        t.source.as_str(),
    )
    .fetch_optional(db)
    .await?;
    Ok(applied.is_some())
}

/// Position in a newest-first listing: the last row of the previous page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListCursor {
    pub created_at: DateTime<Utc>,
    pub id: Uuid,
}

/// Up to `limit` of `owner`'s jobs, newest first, strictly after `after`.
pub async fn list_owned<'e>(
    db: impl PgExecutor<'e>,
    owner: Owner,
    after: Option<ListCursor>,
    limit: i64,
) -> Result<Vec<Job>, sqlx::Error> {
    sqlx::query_as!(
        JobRow,
        r#"SELECT id, owner_user_id, owner_client_id, filename, media_type, size_bytes,
                  page_count, status, handwritten, upstream_trace_id, upstream_project_id,
                  upstream_status,
                  progress, error_code, error_message, last_event_at, created_at, updated_at,
                  finished_at
             FROM jobs
            WHERE (owner_user_id = $1 OR owner_client_id = $2)
              AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4::uuid))
            ORDER BY created_at DESC, id DESC
            LIMIT $5"#,
        owner.user_id(),
        owner.client_id(),
        after.map(|c| c.created_at),
        after.map(|c| c.id),
        limit,
    )
    .fetch_all(db)
    .await?
    .into_iter()
    .map(Job::try_from)
    .collect()
}

/// A job a tracker instance has taken the lease on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub id: Uuid,
    pub trace_id: String,
    /// `projectId` from the upload response, sent back on status calls.
    pub project_id: Option<String>,
    /// Sent as `isHandWritten=true` on the SSE status call when set.
    pub handwritten: bool,
    pub status: JobStatus,
    pub created_at: DateTime<Utc>,
    /// Another lease holder tracked it before (restart or crashed instance),
    /// so it resumes by progress polling instead of opening the SSE stream.
    pub recovered: bool,
}

/// Leases up to `limit` active jobs whose lease is free or expired, oldest
/// first. Rows locked by a concurrent claim are skipped, so two instances
/// never take the same job.
pub async fn claim<'e>(
    db: impl PgExecutor<'e>,
    instance: &str,
    lease: std::time::Duration,
    limit: i64,
) -> Result<Vec<Claimed>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"WITH candidates AS (
            SELECT id, lease_owner AS previous_owner FROM jobs
             WHERE status IN ('processing', 'queued')
               AND upstream_trace_id IS NOT NULL
               AND (lease_expires_at IS NULL OR lease_expires_at < now())
             ORDER BY created_at
             FOR UPDATE SKIP LOCKED
             LIMIT $2
         )
         UPDATE jobs AS j
            SET lease_owner = $1, lease_expires_at = now() + make_interval(secs => $3)
           FROM candidates AS c
          WHERE j.id = c.id
         RETURNING j.id, j.upstream_trace_id AS "trace_id!", j.upstream_project_id,
                   j.handwritten, j.status, j.created_at, c.previous_owner"#,
        instance,
        limit,
        lease.as_secs_f64(),
    )
    .fetch_all(db)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(Claimed {
                id: r.id,
                trace_id: r.trace_id,
                project_id: r.upstream_project_id,
                handwritten: r.handwritten,
                status: parse_status(&r.status)?,
                created_at: r.created_at,
                recovered: r.previous_owner.is_some(),
            })
        })
        .collect()
}

/// Extends the leases `instance` still holds among `ids`; returns those IDs.
/// A job missing from the result was lost (expired and taken) or finished.
pub async fn renew_leases<'e>(
    db: impl PgExecutor<'e>,
    instance: &str,
    ids: &[Uuid],
    lease: std::time::Duration,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar!(
        "UPDATE jobs SET lease_expires_at = now() + make_interval(secs => $3)
          WHERE id = ANY($2) AND lease_owner = $1 AND status IN ('processing', 'queued')
         RETURNING id",
        instance,
        ids,
        lease.as_secs_f64(),
    )
    .fetch_all(db)
    .await
}

/// Frees the leases of `instance` (graceful shutdown) so another instance
/// resumes those jobs at once. The owner is kept, which marks them recovered.
pub async fn release_leases<'e>(
    db: impl PgExecutor<'e>,
    instance: &str,
) -> Result<u64, sqlx::Error> {
    let done = sqlx::query!(
        "UPDATE jobs SET lease_expires_at = NULL
          WHERE lease_owner = $1 AND status IN ('processing', 'queued')",
        instance
    )
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

/// Jobs still `submitting` longer than `older_than` after creation: their
/// upload task died with the process (the upload itself is bounded by its timeout).
pub async fn stale_submitting<'e>(
    db: impl PgExecutor<'e>,
    older_than: std::time::Duration,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT id FROM jobs
          WHERE status = 'submitting' AND created_at < now() - make_interval(secs => $1)",
        older_than.as_secs_f64(),
    )
    .fetch_all(db)
    .await
}

/// Number of jobs per status, for the `jobs_by_status` gauge.
pub async fn count_by_status<'e>(
    db: impl PgExecutor<'e>,
) -> Result<Vec<(JobStatus, i64)>, sqlx::Error> {
    let rows = sqlx::query!(r#"SELECT status, count(*) AS "count!" FROM jobs GROUP BY status"#)
        .fetch_all(db)
        .await?;
    rows.into_iter()
        .map(|r| Ok((parse_status(&r.status)?, r.count)))
        .collect()
}

/// Deletes jobs that finished more than `retention_days` ago, with their
/// history (`job_events` cascades). Audit entries are separate and stay
/// (service-operations spec "Audit retention independent of jobs"). Jobs still
/// active are never purged; the tracking timeout ends them long before.
pub async fn purge_finished<'e>(
    db: impl PgExecutor<'e>,
    retention_days: u32,
) -> Result<u64, sqlx::Error> {
    let days = i32::try_from(retention_days).unwrap_or(i32::MAX);
    let done = sqlx::query!(
        "DELETE FROM jobs
          WHERE status IN ('completed', 'failed')
            AND finished_at < now() - make_interval(days => $1)",
        days
    )
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

/// A job's status history, oldest first.
pub async fn events<'e>(
    db: impl PgExecutor<'e>,
    job_id: Uuid,
) -> Result<Vec<JobEvent>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT source, upstream_status, status, progress, occurred_at, recorded_at
         FROM job_events WHERE job_id = $1 ORDER BY id",
        job_id
    )
    .fetch_all(db)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(JobEvent {
                source: EventSource::parse(&r.source)
                    .ok_or_else(|| decode_error("job_events.source", &r.source))?,
                upstream_status: r.upstream_status,
                status: parse_status(&r.status)?,
                progress: r.progress.and_then(progress_from_json),
                occurred_at: r.occurred_at,
                recorded_at: r.recorded_at,
            })
        })
        .collect()
}

fn parse_status(s: &str) -> Result<JobStatus, sqlx::Error> {
    JobStatus::parse(s).ok_or_else(|| decode_error("jobs.status", s))
}

fn progress_to_json(progress: &Progress) -> Result<Value, sqlx::Error> {
    serde_json::to_value(progress).map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

/// Stored progress is written by us; an unreadable value is dropped rather
/// than failing the whole read.
fn progress_from_json(value: Value) -> Option<Progress> {
    serde_json::from_value(value).ok()
}

fn decode_error(column: &str, value: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("unexpected value in {column}: {value}").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_strings_round_trip() {
        for status in JobStatus::ALL {
            assert_eq!(JobStatus::parse(status.as_str()), Some(status));
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                Value::String(status.as_str().into())
            );
        }
        assert_eq!(JobStatus::parse("COMPLETED"), None);
    }

    #[test]
    fn only_completed_and_failed_are_terminal() {
        let terminal: Vec<_> = JobStatus::ALL
            .into_iter()
            .filter(|s| s.is_terminal())
            .collect();
        assert_eq!(terminal, [JobStatus::Completed, JobStatus::Failed]);
    }

    #[test]
    fn sources_round_trip() {
        for source in EventSource::ALL {
            assert_eq!(EventSource::parse(source.as_str()), Some(source));
        }
    }

    #[test]
    fn owner_columns() {
        let id = Uuid::now_v7();
        assert_eq!(Owner::User(id).user_id(), Some(id));
        assert_eq!(Owner::User(id).client_id(), None);
        assert_eq!(Owner::from_columns(None, Some(id)), Some(Owner::Client(id)));
        assert_eq!(Owner::from_columns(Some(id), Some(id)), None);
        assert_eq!(Owner::from_columns(None, None), None);
    }
}
