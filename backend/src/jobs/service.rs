//! Job operations shared by the machine and web APIs: submit (design D7
//! "Submit, inline"; ocr-jobs spec "Job creation"), read, list, and result
//! download (design D8).
//!
//! upload slot → read the single `file` part → validate → active-job cap +
//! insert → gateway upload → store the trace and mark `processing` → wake the
//! tracker → 202. The document exists only in memory: the buffer is dropped
//! once the gateway upload returns, and nothing is written to disk.

use std::net::IpAddr;

use axum::{
    body::Body,
    extract::Multipart,
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use bytes::Bytes;
use chrono::Utc;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

use super::{
    repo::{self, EventSource, JobError, JobStatus, ListCursor, NewJob, Owner, Transition},
    upload,
    validation::{self, Document, Limits},
    view::JobView,
};
use crate::{
    app::AppState,
    audit::{self, Action, Actor, Outcome, Target},
    error::{ApiError, ApiResult, ErrorCode},
    gateway::ResultFormat,
};

/// `Retry-After` (seconds) when every upload slot is taken.
pub const BUSY_RETRY_AFTER_SECS: u64 = 5;

/// One of the `OCR_MAX_CONCURRENT_UPLOADS` slots. Holding it is what allows a
/// request body to be buffered; it is released when the gateway upload ends.
#[derive(Debug)]
pub struct UploadPermit {
    _slot: OwnedSemaphorePermit,
}

impl UploadPermit {
    /// Takes a slot without waiting: 503 `BUSY` with `Retry-After` when none is free.
    pub fn try_acquire(state: &AppState) -> ApiResult<Self> {
        state
            .upload_slots
            .clone()
            .try_acquire_owned()
            .map(|slot| Self { _slot: slot })
            .map_err(|_| ApiError::new(ErrorCode::Busy).with_retry_after(BUSY_RETRY_AFTER_SECS))
    }
}

/// Who is calling a job endpoint: the owner for SQL scoping, the actor and
/// source address for the audit trail.
#[derive(Debug, Clone)]
pub struct Caller {
    pub owner: Owner,
    pub actor: Actor,
    pub source_ip: Option<IpAddr>,
}

/// The 202 response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct Submitted {
    pub id: Uuid,
    pub status: JobStatus,
    pub pages: u32,
}

impl IntoResponse for Submitted {
    fn into_response(self) -> Response {
        (StatusCode::ACCEPTED, Json(self)).into_response()
    }
}

/// Runs a submission. Validation failures and the active-job cap reject the
/// request before anything reaches the gateway. A gateway failure leaves the
/// job `failed` with the gateway error code and returns that error.
pub async fn submit(
    state: &AppState,
    who: &Caller,
    permit: UploadPermit,
    multipart: Multipart,
) -> ApiResult<Submitted> {
    let limits = &state.config.limits;
    let upload::Submission { file, handwritten } =
        upload::read_submission(multipart, limits.max_upload_bytes).await?;
    let doc = validation::validate(file.bytes.clone(), Limits::from(limits)).await?;
    let new_job = NewJob {
        owner: who.owner,
        filename: &file.filename,
        media_type: doc.media_type,
        size_bytes: u64::try_from(file.bytes.len()).unwrap_or(u64::MAX),
        pages: doc.pages,
        handwritten,
    };
    let id = repo::insert_capped(&state.db, &new_job, limits.max_active_jobs_per_principal)
        .await?
        .ok_or_else(|| ApiError::new(ErrorCode::TooManyActiveJobs))?;

    // From here the job exists. Finish it in its own task so a client that
    // disconnects mid-upload cannot leave it stuck in `submitting`.
    let upload = Upload {
        state: state.clone(),
        who: who.clone(),
        id,
        doc,
        filename: file.filename,
        bytes: file.bytes,
        _permit: permit,
    };
    tokio::spawn(upload.run())
        .await
        .map_err(|err| ApiError::internal(anyhow::anyhow!("submit task failed: {err}")))?
}

struct Upload {
    state: AppState,
    who: Caller,
    id: Uuid,
    doc: Document,
    filename: String,
    bytes: Bytes,
    _permit: UploadPermit,
}

impl Upload {
    async fn run(self) -> ApiResult<Submitted> {
        let Self {
            state,
            who,
            id,
            doc,
            filename,
            bytes,
            _permit,
        } = self;
        let size = bytes.len();
        let uploaded = state
            .gateway
            .upload(bytes, &filename, doc.media_type.mime())
            .await;
        drop(_permit);

        let mut details = json!({
            "pages": doc.pages,
            "mediaType": doc.media_type.mime(),
            "sizeBytes": size,
        });
        match uploaded {
            Ok(accepted) => {
                repo::record_upload(
                    &state.db,
                    id,
                    &accepted.trace_id,
                    accepted.project_id.as_deref(),
                )
                .await?;
                state.tracker_wake.notify_one();
                record(
                    &state,
                    &who,
                    Action::JobSubmit,
                    id,
                    Outcome::Success,
                    details,
                )
                .await;
                Ok(Submitted {
                    id,
                    status: JobStatus::Processing,
                    pages: doc.pages,
                })
            }
            Err(err) => {
                let code = err.code();
                let failed =
                    Transition::failed(JobError::new(code), EventSource::System, Utc::now());
                repo::apply_transition(&state.db, id, &failed).await?;
                details["errorCode"] = json!(code.as_str());
                record(
                    &state,
                    &who,
                    Action::JobSubmit,
                    id,
                    Outcome::Failure,
                    details,
                )
                .await;
                Err(ApiError::from(err))
            }
        }
    }
}

/// Writes a job audit entry. The gateway call already happened, so a failed
/// write is logged rather than turned into an error the client would answer
/// by repeating the request.
async fn record(
    state: &AppState,
    who: &Caller,
    action: Action,
    id: Uuid,
    outcome: Outcome,
    details: serde_json::Value,
) {
    let written = audit::record(
        &state.db,
        &who.actor,
        action,
        Some(&Target::job(id)),
        who.source_ip,
        outcome,
        details,
    )
    .await;
    if let Err(err) = written {
        tracing::error!(job = %id, action = action.as_str(), error = %err, "cannot write audit entry");
    }
}

/// Page size when the client gives none, and the cap on what it may ask for.
pub const DEFAULT_PAGE_SIZE: u32 = 20;
pub const MAX_PAGE_SIZE: u32 = 100;

/// `GET …/jobs` query parameters.
#[derive(Debug, Clone, Default, Deserialize, utoipa::IntoParams)]
pub struct ListParams {
    /// Page size, 1-100 (default 20).
    #[param(minimum = 1, maximum = 100, example = 20)]
    pub limit: Option<u32>,
    /// The `nextCursor` of the previous page.
    pub cursor: Option<String>,
}

/// One page of a newest-first job listing.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct JobPage {
    pub jobs: Vec<JobView>,
    /// Pass back as `cursor` for the next page; absent on the last page.
    pub next_cursor: Option<String>,
}

/// `GET …/jobs/{id}`: the caller's own job, else 404 `JOB_NOT_FOUND`.
pub async fn read(state: &AppState, caller: &Caller, id: Uuid) -> ApiResult<JobView> {
    repo::get_owned(&state.db, id, caller.owner)
        .await?
        .map(|job| JobView::from(&job))
        .ok_or_else(|| ApiError::new(ErrorCode::JobNotFound))
}

/// `GET …/jobs`: the caller's jobs, newest first, `limit` clamped to 1..=100.
pub async fn list(state: &AppState, caller: &Caller, params: &ListParams) -> ApiResult<JobPage> {
    let limit = params
        .limit
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);
    let after = params
        .cursor
        .as_deref()
        .map(|c| {
            decode_cursor(c)
                .ok_or_else(|| ApiError::new(ErrorCode::BadRequest).with_message("Invalid cursor."))
        })
        .transpose()?;
    let mut jobs = repo::list_owned(&state.db, caller.owner, after, i64::from(limit) + 1).await?;
    let next_cursor = if jobs.len() > limit as usize {
        jobs.truncate(limit as usize);
        jobs.last().map(|last| {
            encode_cursor(ListCursor {
                created_at: last.created_at,
                id: last.id,
            })
        })
    } else {
        None
    };
    Ok(JobPage {
        jobs: jobs.iter().map(JobView::from).collect(),
        next_cursor,
    })
}

pub fn encode_cursor(cursor: ListCursor) -> String {
    URL_SAFE_NO_PAD.encode(format!(
        "{}.{}",
        cursor.created_at.timestamp_micros(),
        cursor.id
    ))
}

pub fn decode_cursor(raw: &str) -> Option<ListCursor> {
    let text = String::from_utf8(URL_SAFE_NO_PAD.decode(raw).ok()?).ok()?;
    let (micros, id) = text.split_once('.')?;
    Some(ListCursor {
        created_at: chrono::DateTime::from_timestamp_micros(micros.parse().ok()?)?,
        id: id.parse().ok()?,
    })
}

/// `GET …/jobs/{id}/result?format=txt|docx` (design D8): checks the format,
/// ownership, and completion, then streams the gateway body through with our
/// own headers. Gateway headers are never forwarded, and nothing is stored.
pub async fn download(
    state: &AppState,
    caller: &Caller,
    id: Uuid,
    format: &str,
) -> ApiResult<Response> {
    let format =
        ResultFormat::parse(format).ok_or_else(|| ApiError::new(ErrorCode::UnsupportedFormat))?;
    let job = repo::get_owned(&state.db, id, caller.owner)
        .await?
        .ok_or_else(|| ApiError::new(ErrorCode::JobNotFound))?;
    if job.status != JobStatus::Completed {
        return Err(ApiError::new(ErrorCode::JobNotCompleted));
    }
    let trace = job
        .upstream_trace_id
        .as_deref()
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("completed job {id} has no trace")))?;

    let mut details = json!({ "format": format.as_str() });
    let project = job.upstream_project_id.as_deref();
    let body = match state.gateway.download(trace, project, format).await {
        Ok(body) => body,
        Err(err) => {
            details["errorCode"] = json!(err.code().as_str());
            record(
                state,
                caller,
                Action::JobDownload,
                id,
                Outcome::Failure,
                details,
            )
            .await;
            return Err(ApiError::from(err));
        }
    };
    record(
        state,
        caller,
        Action::JobDownload,
        id,
        Outcome::Success,
        details,
    )
    .await;

    let mut response = Body::from_stream(body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(result_media_type(format)),
    );
    if let Ok(value) = HeaderValue::from_str(&content_disposition(&job.filename, format)) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

const fn result_media_type(format: ResultFormat) -> &'static str {
    match format {
        ResultFormat::Txt => "text/plain; charset=utf-8",
        ResultFormat::Docx => {
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        }
    }
}

/// RFC 5987 `attr-char`: everything else in the filename is percent-encoded.
const ATTR_CHAR: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'!')
    .remove(b'#')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b'-')
    .remove(b'.')
    .remove(b'^')
    .remove(b'_')
    .remove(b'`')
    .remove(b'|')
    .remove(b'~');

/// `attachment; filename*=UTF-8''<stem>.<ext>`: the stored name without its
/// extension, with characters that are unsafe in file names replaced.
fn content_disposition(filename: &str, format: ResultFormat) -> String {
    let name = upload::sanitize_filename(filename);
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.trim().is_empty() => stem,
        _ => name.as_str(),
    };
    let stem: String = stem
        .chars()
        .map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c })
        .collect();
    format!(
        "attachment; filename*=UTF-8''{}.{}",
        utf8_percent_encode(stem.trim(), ATTR_CHAR),
        format.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_is_an_encoded_attachment_name() {
        let cd = |name| content_disposition(name, ResultFormat::Txt);
        assert_eq!(cd("scan.pdf"), "attachment; filename*=UTF-8''scan.txt");
        assert_eq!(
            content_disposition("scan.pdf", ResultFormat::Docx),
            "attachment; filename*=UTF-8''scan.docx"
        );
        assert_eq!(cd("a b.c.tiff"), "attachment; filename*=UTF-8''a%20b.c.txt");
        assert_eq!(
            cd("নথি.pdf"),
            "attachment; filename*=UTF-8''%E0%A6%A8%E0%A6%A5%E0%A6%BF.txt"
        );
        assert_eq!(cd("noext"), "attachment; filename*=UTF-8''noext.txt");
        assert_eq!(cd(".pdf"), "attachment; filename*=UTF-8''.pdf.txt");
        assert_eq!(cd(""), "attachment; filename*=UTF-8''document.txt");
        // Header injection and unsafe file-name characters cannot survive.
        assert_eq!(
            cd("x\"; filename=evil.exe\r\nSet-Cookie: a=b.pdf"),
            "attachment; filename*=UTF-8''x_%3B%20filename%3Devil.exeSet-Cookie_%20a%3Db.txt"
        );
        assert_eq!(cd("a:b*c?.pdf"), "attachment; filename*=UTF-8''a_b_c_.txt");
    }

    #[test]
    fn cursor_round_trips_and_rejects_garbage() {
        let cursor = ListCursor {
            created_at: chrono::DateTime::from_timestamp_micros(1_793_795_000_123_456).unwrap(),
            id: Uuid::now_v7(),
        };
        assert_eq!(decode_cursor(&encode_cursor(cursor)), Some(cursor));
        for bad in [
            "",
            "%%%",
            "bm90LWEtY3Vyc29y",
            &URL_SAFE_NO_PAD.encode("12.not-a-uuid"),
        ] {
            assert_eq!(decode_cursor(bad), None, "{bad}");
        }
    }
}
