//! Uniform API errors (service-operations spec, "Uniform error responses").
//!
//! Every error body is `{"code", "message", "requestId"}` plus optional
//! `details`. Internal errors are logged with their cause and returned with a
//! generic message, so SQL, upstream bodies, and file paths never reach a client.

use std::borrow::Cow;

use axum::{
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::http::request_id;

macro_rules! error_codes {
    ($( $variant:ident => ($code:literal, $status:ident, $msg:literal) ),+ $(,)?) => {
        /// Stable, machine-readable error codes.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ErrorCode { $($variant),+ }

        impl ErrorCode {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $code),+ }
            }
            pub const fn status(self) -> StatusCode {
                match self { $(Self::$variant => StatusCode::$status),+ }
            }
            pub const fn default_message(self) -> &'static str {
                match self { $(Self::$variant => $msg),+ }
            }
        }
    };
}

error_codes! {
    BadRequest => ("BAD_REQUEST", BAD_REQUEST, "The request is malformed."),
    Unauthorized => ("UNAUTHORIZED", UNAUTHORIZED, "Authentication is required."),
    InvalidCredentials => ("INVALID_CREDENTIALS", UNAUTHORIZED, "Invalid username or password."),
    Forbidden => ("FORBIDDEN", FORBIDDEN, "You do not have permission to do this."),
    CsrfFailed => ("CSRF_FAILED", FORBIDDEN, "The request failed CSRF validation."),
    NotFound => ("NOT_FOUND", NOT_FOUND, "Not found."),
    JobNotFound => ("JOB_NOT_FOUND", NOT_FOUND, "Job not found."),
    MethodNotAllowed => ("METHOD_NOT_ALLOWED", METHOD_NOT_ALLOWED, "Method not allowed."),
    RequestTimeout => ("REQUEST_TIMEOUT", REQUEST_TIMEOUT, "The request took too long."),
    Conflict => ("CONFLICT", CONFLICT, "The request conflicts with the current state."),
    JobNotCompleted => ("JOB_NOT_COMPLETED", CONFLICT, "The job has not completed yet."),
    LastAdmin => ("LAST_ADMIN", CONFLICT, "The last active admin cannot be disabled or demoted."),
    ResultUnavailable => ("RESULT_UNAVAILABLE", GONE, "The result is no longer available from the OCR gateway."),
    PayloadTooLarge => ("PAYLOAD_TOO_LARGE", PAYLOAD_TOO_LARGE, "The upload is too large."),
    UnsupportedMediaType => ("UNSUPPORTED_MEDIA_TYPE", UNSUPPORTED_MEDIA_TYPE, "Only PDF, PNG, JPEG and TIFF documents are accepted."),
    UnsupportedFormat => ("UNSUPPORTED_FORMAT", BAD_REQUEST, "Unsupported result format; use txt or docx."),
    ValidationFailed => ("VALIDATION_FAILED", UNPROCESSABLE_ENTITY, "The request is invalid."),
    PageLimitExceeded => ("PAGE_LIMIT_EXCEEDED", UNPROCESSABLE_ENTITY, "The document has more pages than allowed."),
    ImageTooLarge => ("IMAGE_TOO_LARGE", UNPROCESSABLE_ENTITY, "The image dimensions are too large."),
    DocumentUnreadable => ("DOCUMENT_UNREADABLE", UNPROCESSABLE_ENTITY, "The document could not be read."),
    DocumentEncrypted => ("DOCUMENT_ENCRYPTED", UNPROCESSABLE_ENTITY, "Password-protected documents are not supported."),
    WeakPassword => ("WEAK_PASSWORD", UNPROCESSABLE_ENTITY, "The password is too weak."),
    RateLimited => ("RATE_LIMITED", TOO_MANY_REQUESTS, "Too many requests; try again later."),
    TooManyActiveJobs => ("TOO_MANY_ACTIVE_JOBS", TOO_MANY_REQUESTS, "Too many jobs are in progress; wait for one to finish."),
    Internal => ("INTERNAL_ERROR", INTERNAL_SERVER_ERROR, "An internal error occurred."),
    GatewayUnavailable => ("GATEWAY_UNAVAILABLE", BAD_GATEWAY, "The OCR gateway is unavailable."),
    GatewayAuthFailed => ("GATEWAY_AUTH_FAILED", BAD_GATEWAY, "The OCR gateway rejected the service credentials."),
    GatewayBadResponse => ("GATEWAY_BAD_RESPONSE", BAD_GATEWAY, "The OCR gateway returned an unexpected response."),
    GatewayUploadUncertain => ("GATEWAY_UPLOAD_UNCERTAIN", GATEWAY_TIMEOUT, "The upload outcome is unknown; resubmit the document."),
    GatewayTimeout => ("GATEWAY_TIMEOUT", GATEWAY_TIMEOUT, "The OCR gateway did not finish in time."),
    GatewayOcrFailed => ("GATEWAY_OCR_FAILED", BAD_GATEWAY, "The OCR gateway failed to process the document."),
    Busy => ("BUSY", SERVICE_UNAVAILABLE, "The service is busy; try again shortly."),
}

/// Response extension marking a body as final: the error-normalizing
/// middleware leaves such responses untouched.
#[derive(Debug, Clone, Copy)]
pub struct FinalBody;

/// An API error rendered as the uniform JSON body.
#[derive(Debug)]
pub struct ApiError {
    code: ErrorCode,
    status: StatusCode,
    message: Cow<'static, str>,
    details: Option<serde_json::Value>,
    retry_after_secs: Option<u64>,
    source: Option<anyhow::Error>,
}

impl ApiError {
    pub fn new(code: ErrorCode) -> Self {
        Self {
            code,
            status: code.status(),
            message: Cow::Borrowed(code.default_message()),
            details: None,
            retry_after_secs: None,
            source: None,
        }
    }

    /// An internal error. `source` is logged, never returned.
    pub fn internal(source: impl Into<anyhow::Error>) -> Self {
        Self {
            source: Some(source.into()),
            ..Self::new(ErrorCode::Internal)
        }
    }

    pub fn with_message(mut self, message: impl Into<Cow<'static, str>>) -> Self {
        self.message = message.into();
        self
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_retry_after(mut self, secs: u64) -> Self {
        self.retry_after_secs = Some(secs);
        self
    }

    /// Keeps the code but answers with another status (used when normalizing
    /// framework responses whose status has no dedicated code).
    pub(crate) fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }
}

impl From<ErrorCode> for ApiError {
    fn from(code: ErrorCode) -> Self {
        Self::new(code)
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        Self::internal(err)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        Self::internal(err)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody<'a> {
    code: &'static str,
    message: &'a str,
    request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<&'a serde_json::Value>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let Some(source) = &self.source {
            tracing::error!(code = self.code.as_str(), error = %format!("{source:#}"), "internal error");
        }
        let request_id = request_id::current().unwrap_or_else(|| "-".to_owned());
        let body = serde_json::to_vec(&ErrorBody {
            code: self.code.as_str(),
            message: &self.message,
            request_id: &request_id,
            details: self.details.as_ref(),
        })
        .unwrap_or_else(|_| br#"{"code":"INTERNAL_ERROR"}"#.to_vec());

        let mut response = (self.status, body).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(secs) = self.retry_after_secs {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        response.extensions_mut().insert(FinalBody);
        response
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;

    async fn body_of(resp: Response) -> (StatusCode, serde_json::Value, String) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        (status, serde_json::from_str(&text).unwrap(), text)
    }

    #[tokio::test]
    async fn sqlx_error_is_generic_internal_error() {
        let err = sqlx::Error::Protocol(
            "syntax error at or near \"SELECT password_hash FROM users\"".into(),
        );
        let resp = request_id::scope(request_id::RequestId::generate(), async {
            ApiError::from(err).into_response()
        })
        .await;
        let (status, json, text) = body_of(resp).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(json["code"], "INTERNAL_ERROR");
        assert_eq!(json["message"], ErrorCode::Internal.default_message());
        assert!(json["requestId"].as_str().is_some_and(|s| s.len() == 36));
        assert!(!text.contains("SELECT"));
        assert!(!text.contains("password_hash"));
    }

    #[tokio::test]
    async fn details_and_retry_after() {
        let resp = ApiError::new(ErrorCode::PageLimitExceeded)
            .with_details(serde_json::json!({"pages": 21, "maxPages": 20}))
            .with_retry_after(3)
            .into_response();
        assert_eq!(resp.headers()[header::RETRY_AFTER], "3");
        let (status, json, _) = body_of(resp).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(json["code"], "PAGE_LIMIT_EXCEEDED");
        assert_eq!(json["details"]["maxPages"], 20);
        assert_eq!(json["requestId"], "-");
    }
}
