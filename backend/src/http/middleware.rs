//! Request-level middleware: request ID, logging, metrics, uniform error bodies.

use std::time::Instant;

use axum::{
    extract::{MatchedPath, Request},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tower::BoxError;
use tracing::Instrument;

use super::request_id::{self, RequestId};
use crate::{
    error::{ApiError, ErrorCode, FinalBody},
    telemetry::RedactedHeaders,
};

/// Route label for requests that matched no route (keeps label cardinality bounded).
const UNMATCHED: &str = "unmatched";

/// Assigns a fresh request ID (any inbound `X-Request-Id` is ignored), runs the
/// request inside a span carrying it, logs and measures the outcome, and echoes
/// the ID in the response.
pub async fn request_context(mut req: Request, next: Next) -> Response {
    let id = RequestId::generate();
    req.headers_mut().remove(&request_id::HEADER);
    req.extensions_mut().insert(id.clone());

    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| UNMATCHED.to_owned(), |p| p.as_str().to_owned());
    let span = tracing::info_span!("request", request_id = %id, method = %method, route = %route);
    let started = Instant::now();

    let mut response = request_id::scope(
        id.clone(),
        async move {
            tracing::debug!(
                path = %req.uri().path(),
                headers = %RedactedHeaders(req.headers()),
                "request received"
            );
            next.run(req).await
        }
        .instrument(span.clone()),
    )
    .await;

    let status = response.status();
    let elapsed = started.elapsed();
    span.in_scope(|| {
        tracing::info!(
            status = status.as_u16(),
            latency_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "request completed"
        );
    });
    let labels = [
        ("method", method.to_string()),
        ("route", route),
        ("status", status.as_u16().to_string()),
    ];
    metrics::counter!("http_requests_total", &labels).increment(1);
    metrics::histogram!("http_request_duration_seconds", &labels).record(elapsed.as_secs_f64());

    if let Ok(value) = HeaderValue::from_str(id.as_str()) {
        response.headers_mut().insert(request_id::HEADER, value);
    }
    response
}

/// Replaces any error response that did not come from [`ApiError`] (framework
/// 404/405, extractor rejections, tower timeouts and body limits) with the
/// uniform JSON body, so no framework text or fingerprint reaches clients.
pub async fn normalize_errors(req: Request, next: Next) -> Response {
    let response = next.run(req).await;
    let status = response.status();
    if !(status.is_client_error() || status.is_server_error())
        || response.extensions().get::<FinalBody>().is_some()
    {
        return response;
    }
    let code = match status {
        StatusCode::BAD_REQUEST => ErrorCode::BadRequest,
        StatusCode::UNAUTHORIZED => ErrorCode::Unauthorized,
        StatusCode::FORBIDDEN => ErrorCode::Forbidden,
        StatusCode::NOT_FOUND => ErrorCode::NotFound,
        StatusCode::METHOD_NOT_ALLOWED => ErrorCode::MethodNotAllowed,
        StatusCode::REQUEST_TIMEOUT => ErrorCode::RequestTimeout,
        StatusCode::PAYLOAD_TOO_LARGE => ErrorCode::PayloadTooLarge,
        StatusCode::UNSUPPORTED_MEDIA_TYPE => ErrorCode::UnsupportedMediaType,
        StatusCode::UNPROCESSABLE_ENTITY => ErrorCode::ValidationFailed,
        StatusCode::TOO_MANY_REQUESTS => ErrorCode::RateLimited,
        StatusCode::SERVICE_UNAVAILABLE => ErrorCode::Busy,
        s if s.is_client_error() => ErrorCode::BadRequest,
        _ => ErrorCode::Internal,
    };
    let mut normalized = ApiError::new(code).with_status(status).into_response();
    for name in [header::ALLOW, header::RETRY_AFTER] {
        if let Some(value) = response.headers().get(&name) {
            normalized.headers_mut().insert(name, value.clone());
        }
    }
    normalized
}

/// Error handler for the load-shedding layer: the concurrency cap is reached.
pub async fn overloaded(_err: BoxError) -> ApiError {
    ApiError::new(ErrorCode::Busy).with_retry_after(1)
}

/// Router fallback: unknown routes.
pub async fn not_found() -> impl IntoResponse {
    ApiError::new(ErrorCode::NotFound)
}
