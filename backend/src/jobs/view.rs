//! The job as clients see it (ocr-jobs spec "Job status model", "Job
//! ownership isolation"). Upstream identifiers (`traceId`, `projectId`) and
//! lease bookkeeping are deliberately absent.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use super::repo::{Job, JobStatus};

/// A job as the machine API and the web UI report it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub id: Uuid,
    pub status: JobStatus,
    /// The uploaded file's name.
    pub filename: String,
    /// Detected from the content, not the file name.
    #[schema(example = "application/pdf")]
    pub media_type: &'static str,
    pub pages: i32,
    pub size_bytes: i64,
    /// The submission's `isHandWritten` flag; `false` when it was not sent.
    pub is_hand_written: bool,
    /// Present while the OCR gateway reports progress.
    pub progress: Option<ProgressView>,
    /// Present only when `status` is `failed`.
    pub error: Option<ErrorView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Set once the job is `completed` or `failed`.
    pub finished_at: Option<DateTime<Utc>>,
}

/// Page counts reported by the OCR gateway while a job is queued or processing.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgressView {
    pub total_pages: Option<i64>,
    pub processed_pages: Option<i64>,
    pub queued_pages: Option<i64>,
    pub processing_pages: Option<i64>,
    /// Passed through from the gateway; its shape is not guaranteed.
    #[schema(value_type = Option<Object>)]
    pub estimated_time: Option<Value>,
}

/// Why a job failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ErrorView {
    /// `GATEWAY_OCR_FAILED`, `GATEWAY_TIMEOUT`, or another gateway error code.
    #[schema(example = "GATEWAY_OCR_FAILED")]
    pub code: String,
    pub message: String,
}

impl From<&Job> for JobView {
    fn from(job: &Job) -> Self {
        Self {
            id: job.id,
            status: job.status,
            filename: job.filename.clone(),
            media_type: job.media_type.mime(),
            pages: job.page_count,
            size_bytes: job.size_bytes,
            is_hand_written: job.handwritten,
            progress: job.progress.as_ref().map(|p| ProgressView {
                total_pages: p.total_pages,
                processed_pages: p.processed_pages,
                queued_pages: p.queued_pages,
                processing_pages: p.processing_pages,
                estimated_time: p.estimated_time.clone(),
            }),
            error: match (job.status, &job.error_code) {
                (JobStatus::Failed, Some(code)) => Some(ErrorView {
                    code: code.clone(),
                    message: job.error_message.clone().unwrap_or_default(),
                }),
                _ => None,
            },
            created_at: job.created_at,
            updated_at: job.updated_at,
            finished_at: job.finished_at,
        }
    }
}
