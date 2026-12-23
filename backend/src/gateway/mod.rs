//! OCR Gateway V3.0 client (design D10, ocr-gateway-client spec).
//!
//! This is the only code that holds or uses the gateway credentials.

pub mod check;
pub mod sign;

use std::{
    pin::Pin,
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::http::{header::AUTHORIZATION, HeaderValue};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::{Stream, StreamExt};
use rand::Rng;
use reqwest::{multipart, Method, RequestBuilder, Response, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use url::Url;
use zeroize::Zeroizing;

use crate::{
    config::GatewayConfig,
    error::{ApiError, ErrorCode},
};

/// Gateway endpoints, used as the bounded `endpoint` metric label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Upload,
    SseStatus,
    Progress,
    Download,
    WebhookDeliveries,
}

impl Endpoint {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::SseStatus => "sse_status",
            Self::Progress => "progress",
            Self::Download => "download",
            Self::WebhookDeliveries => "webhook_deliveries",
        }
    }
}

/// Result formats offered by the gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultFormat {
    Txt,
    Docx,
}

impl ResultFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "txt" => Some(Self::Txt),
            "docx" => Some(Self::Docx),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Docx => "docx",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// 401/403: bad signature, clock skew, unknown key, IP not whitelisted, or
    /// a proxy's Basic auth.
    #[error("gateway rejected the credentials (HTTP {0})")]
    Auth(u16),
    /// Connection failure, timeout, or 5xx/429 after retries.
    #[error("gateway unavailable: {0}")]
    Unavailable(String),
    /// Unexpected status, redirect, or unparsable body.
    #[error("unexpected gateway response: {0}")]
    BadResponse(String),
    /// 404/410 for a resource (e.g. an expired result).
    #[error("gateway resource gone (HTTP {0})")]
    Gone(u16),
    /// An upload failed after its body may have reached the gateway.
    #[error("upload outcome unknown: {0}")]
    UploadUncertain(String),
    /// The SSE stream was silent for longer than the idle timeout.
    #[error("gateway status stream idle for {0:?}")]
    StreamIdle(Duration),
}

impl GatewayError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Auth(_) => ErrorCode::GatewayAuthFailed,
            Self::Unavailable(_) | Self::StreamIdle(_) => ErrorCode::GatewayUnavailable,
            Self::BadResponse(_) => ErrorCode::GatewayBadResponse,
            Self::Gone(_) => ErrorCode::ResultUnavailable,
            Self::UploadUncertain(_) => ErrorCode::GatewayUploadUncertain,
        }
    }
}

/// Clients get our code and message, never upstream bodies or headers.
impl From<GatewayError> for ApiError {
    fn from(err: GatewayError) -> Self {
        tracing::warn!(error = %err, "gateway call failed");
        ApiError::new(err.code())
    }
}

/// Retry schedule for idempotent calls: full-jitter exponential backoff.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 3,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(4),
        }
    }
}

impl RetryPolicy {
    fn delay(&self, retry: u32) -> Duration {
        let factor = 2u32.saturating_pow(retry.saturating_sub(1));
        let cap = self.base_delay.saturating_mul(factor).min(self.max_delay);
        let millis = u64::try_from(cap.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(rand::thread_rng().gen_range(0..=millis))
    }
}

/// What the gateway returned for an accepted upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadAccepted {
    pub project_id: Option<String>,
    pub trace_id: String,
}

/// `GET /api/ocr/progress/{traceId}`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub estimated_time: Option<Value>,
    #[serde(default, deserialize_with = "lenient_count")]
    pub total_pages: Option<i64>,
    #[serde(default, deserialize_with = "lenient_count")]
    pub processed_pages: Option<i64>,
    #[serde(default, deserialize_with = "lenient_count")]
    pub queued_pages: Option<i64>,
    #[serde(default, deserialize_with = "lenient_count")]
    pub processing_pages: Option<i64>,
}

/// Accepts a number, a numeric string, or null.
fn lenient_count<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(match Option::<Value>::deserialize(d)? {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

/// One entry of the gateway's webhook-delivery listing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDelivery {
    #[serde(alias = "eventID", alias = "event_id")]
    pub event_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, alias = "attempts", alias = "attempt")]
    pub attempt_count: Option<i64>,
    #[serde(
        default,
        alias = "lastStatusCode",
        alias = "lastHttpStatus",
        alias = "responseStatus"
    )]
    pub last_response_status: Option<i64>,
    #[serde(default, alias = "error", alias = "lastErrorMessage")]
    pub last_error: Option<String>,
}

/// Raw SSE stream on the gateway's status endpoint, plus an idle timeout.
pub struct StatusStream {
    inner: Pin<Box<dyn Stream<Item = Result<String, GatewayError>> + Send>>,
    idle: Duration,
}

impl StatusStream {
    /// The next upstream status value, `None` when the stream ended, or
    /// `StreamIdle` after `idle` without any event.
    pub async fn next_status(&mut self) -> Option<Result<String, GatewayError>> {
        match tokio::time::timeout(self.idle, self.inner.next()).await {
            Ok(item) => item,
            Err(_) => Some(Err(GatewayError::StreamIdle(self.idle))),
        }
    }
}

/// A result body streamed straight from the gateway.
pub struct Download {
    pub content_length: Option<u64>,
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
}

impl Stream for Download {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner
            .as_mut()
            .poll_next(cx)
            .map(|item| item.map(|r| r.map_err(std::io::Error::other)))
    }
}

/// Signed client for the OCR Gateway.
#[derive(Clone)]
pub struct GatewayClient {
    unary: reqwest::Client,
    sse: reqwest::Client,
    base_url: Url,
    api_key: SecretString,
    api_secret: SecretString,
    /// Precomputed `Authorization: Basic …`, marked sensitive.
    basic_auth: Option<HeaderValue>,
    sign_base_path: bool,
    upload_file_field: String,
    download_format_param: String,
    layout_algorithm: u8,
    request_timeout: Duration,
    upload_timeout: Duration,
    sse_idle_timeout: Duration,
    retry: RetryPolicy,
}

impl GatewayClient {
    pub fn new(cfg: &GatewayConfig) -> anyhow::Result<Self> {
        let unary = reqwest::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(cfg.connect_timeout)
            .timeout(cfg.request_timeout)
            .user_agent(concat!("ocr-backend/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let sse = reqwest::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(cfg.connect_timeout)
            .user_agent(concat!("ocr-backend/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            unary,
            sse,
            base_url: cfg.base_url.clone(),
            api_key: cfg.api_key.clone(),
            api_secret: cfg.api_secret.clone(),
            basic_auth: cfg.basic_auth.as_ref().map(|credential| {
                let value = Zeroizing::new(format!(
                    "Basic {}",
                    STANDARD.encode(credential.expose_secret())
                ));
                sensitive(&value)
            }),
            sign_base_path: cfg.sign_base_path,
            upload_file_field: cfg.upload_file_field.clone(),
            download_format_param: cfg.download_format_param.clone(),
            layout_algorithm: cfg.layout_algorithm,
            request_timeout: cfg.request_timeout,
            upload_timeout: cfg.upload_timeout,
            sse_idle_timeout: cfg.sse_idle_timeout,
            retry: RetryPolicy::default(),
        })
    }

    /// Replaces the retry schedule (tests use short delays).
    pub fn with_retry_policy(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    fn url(&self, relative: &str) -> String {
        format!("{}{relative}", self.base_url.as_str().trim_end_matches('/'))
    }

    /// A request with fresh `X-TIMESTAMP` and `X-SIGNATURE` headers, plus the
    /// proxy's `Authorization: Basic` header when one is configured.
    fn signed(&self, client: &reqwest::Client, method: Method, relative: &str) -> RequestBuilder {
        let timestamp = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        )
        .unwrap_or(i64::MAX);
        let path = sign::signed_path(&self.base_url, relative, self.sign_base_path);
        let signature = sign::sign(
            self.api_secret.expose_secret().as_bytes(),
            timestamp,
            method.as_str(),
            &path,
        );
        tracing::debug!(method = %method, path = %relative, "gateway request");
        let request = client
            .request(method, self.url(relative))
            .header("X-API-KEY", sensitive(self.api_key.expose_secret()))
            .header("X-TIMESTAMP", timestamp.to_string())
            .header("X-SIGNATURE", sensitive(&signature));
        match &self.basic_auth {
            Some(value) => request.header(AUTHORIZATION, value.clone()),
            None => request,
        }
    }

    /// Sends a GET with retries on connection errors, timeouts, 5xx, and 429.
    /// Each attempt is signed anew.
    async fn get_with_retry(
        &self,
        client: &reqwest::Client,
        endpoint: Endpoint,
        relative: &str,
        query: &[(&str, String)],
    ) -> Result<Response, GatewayError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let last = attempt >= self.retry.attempts;
            let started = Instant::now();
            let request = self.signed(client, Method::GET, relative).query(query);
            match request.send().await {
                Ok(response) => {
                    let status = response.status();
                    record_call(endpoint, outcome_for_status(status), started);
                    match classify_status(status) {
                        Disposition::Success => return Ok(response),
                        Disposition::Retryable if !last => {}
                        Disposition::Retryable => {
                            return Err(GatewayError::Unavailable(format!("HTTP {status}")))
                        }
                        Disposition::Fatal(err) => return Err(note_auth(err)),
                    }
                }
                Err(err) => {
                    record_call(endpoint, outcome_for_error(&err), started);
                    if last {
                        return Err(GatewayError::Unavailable(describe(&err)));
                    }
                }
            }
            let delay = self.retry.delay(attempt);
            tracing::info!(
                endpoint = endpoint.as_str(),
                attempt,
                ?delay,
                "retrying gateway call"
            );
            tokio::time::sleep(delay).await;
        }
    }

    /// `POST /api/ocr/upload` (multipart, one file part, never retried).
    pub async fn upload(
        &self,
        file: Bytes,
        filename: &str,
        media_type: &str,
    ) -> Result<UploadAccepted, GatewayError> {
        let length = u64::try_from(file.len()).unwrap_or(u64::MAX);
        let part = multipart::Part::stream_with_length(reqwest::Body::from(file), length)
            .file_name(filename.to_owned())
            .mime_str(media_type)
            .map_err(|e| GatewayError::BadResponse(format!("invalid media type: {e}")))?;
        let form = multipart::Form::new().part(self.upload_file_field.clone(), part);
        let started = Instant::now();
        let result = self
            .signed(&self.unary, Method::POST, "/api/ocr/upload")
            .timeout(self.upload_timeout)
            .multipart(form)
            .send()
            .await;
        let response = match result {
            Ok(response) => response,
            Err(err) => {
                record_call(Endpoint::Upload, outcome_for_error(&err), started);
                // Before a connection exists nothing was sent; afterwards the
                // gateway may have the document, so the outcome is unknown.
                return Err(if err.is_connect() {
                    GatewayError::Unavailable(describe(&err))
                } else {
                    GatewayError::UploadUncertain(describe(&err))
                });
            }
        };
        let status = response.status();
        record_call(Endpoint::Upload, outcome_for_status(status), started);
        match classify_status(status) {
            Disposition::Success => {}
            Disposition::Retryable => {
                return Err(GatewayError::Unavailable(format!("HTTP {status}")))
            }
            Disposition::Fatal(err) => return Err(note_auth(err)),
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| GatewayError::BadResponse("upload response is not JSON".into()))?;
        parse_upload(&body)
    }

    /// Opens `GET /api/sse/status/{traceId}?projectId=`, with `isHandWritten=true`
    /// added for a handwritten job (change add-handwritten-flag, design D5). A
    /// printed job sends no `isHandWritten` at all, so its request is unchanged.
    pub async fn status_stream(
        &self,
        trace_id: &str,
        project_id: Option<&str>,
        handwritten: bool,
    ) -> Result<StatusStream, GatewayError> {
        let relative = format!("/api/sse/status/{}", encode_segment(trace_id));
        let mut query = project_query(project_id);
        if handwritten {
            query.push(("isHandWritten", "true".to_owned()));
        }
        let response = self
            .get_with_retry(&self.sse, Endpoint::SseStatus, &relative, &query)
            .await?;
        let events = response
            .bytes_stream()
            .eventsource()
            .filter_map(|item| async move {
                match item {
                    Ok(event) => status_of_event(&event.event, &event.data).map(Ok),
                    Err(EventStreamError::Transport(err)) => {
                        Some(Err(GatewayError::Unavailable(describe(&err))))
                    }
                    Err(err) => Some(Err(GatewayError::BadResponse(err.to_string()))),
                }
            });
        Ok(StatusStream {
            inner: Box::pin(events),
            idle: self.sse_idle_timeout,
        })
    }

    /// `GET /api/ocr/progress/{traceId}?projectId=`.
    pub async fn progress(
        &self,
        trace_id: &str,
        project_id: Option<&str>,
    ) -> Result<Progress, GatewayError> {
        let relative = format!("/api/ocr/progress/{}", encode_segment(trace_id));
        let response = self
            .get_with_retry(
                &self.unary,
                Endpoint::Progress,
                &relative,
                &project_query(project_id),
            )
            .await?;
        response
            .json()
            .await
            .map_err(|_| GatewayError::BadResponse("progress response is not valid JSON".into()))
    }

    /// `GET /api/ocr/download/{traceId}?projectId=&outputFileType=<txt|docx>&layoutAlgorithm=`,
    /// streamed. The format parameter's name is configurable.
    pub async fn download(
        &self,
        trace_id: &str,
        project_id: Option<&str>,
        format: ResultFormat,
    ) -> Result<Download, GatewayError> {
        let relative = format!("/api/ocr/download/{}", encode_segment(trace_id));
        let mut query: Vec<(&str, String)> = project_query(project_id);
        query.push((
            self.download_format_param.as_str(),
            format.as_str().to_owned(),
        ));
        query.push(("layoutAlgorithm", self.layout_algorithm.to_string()));
        // The body may be large and slow: it is streamed on the client without
        // a total timeout, and only the wait for response headers is bounded.
        let response = tokio::time::timeout(
            self.request_timeout,
            self.get_with_retry(&self.sse, Endpoint::Download, &relative, &query),
        )
        .await
        .map_err(|_| GatewayError::Unavailable("download timed out".into()))??;
        Ok(Download {
            content_length: response.content_length(),
            inner: Box::pin(response.bytes_stream()),
        })
    }

    /// `GET /api/notifications/webhooks?page=&size=` (query not signed).
    pub async fn webhook_deliveries(
        &self,
        page: u32,
        size: u32,
    ) -> Result<Vec<WebhookDelivery>, GatewayError> {
        let response = self
            .get_with_retry(
                &self.unary,
                Endpoint::WebhookDeliveries,
                "/api/notifications/webhooks",
                &[("page", page.to_string()), ("size", size.to_string())],
            )
            .await?;
        let body: Value = response
            .json()
            .await
            .map_err(|_| GatewayError::BadResponse("delivery listing is not JSON".into()))?;
        parse_deliveries(body)
    }
}

fn sensitive(value: &str) -> HeaderValue {
    let mut header = HeaderValue::from_str(value).unwrap_or_else(|_| HeaderValue::from_static(""));
    header.set_sensitive(true);
    header
}

/// Characters escaped in a path segment: everything but ALPHA / DIGIT and the
/// unreserved `-` `_` `~` (RFC 3986). `.` stays escaped so a `.` or `..`
/// segment can never be normalized away.
const SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'~');

/// Trace IDs come from upstream; never let one alter the request path. The
/// signed path is the encoded one, so unreserved characters are left as they
/// are rather than escaped into a form the gateway might not sign alike.
fn encode_segment(segment: &str) -> String {
    percent_encoding::utf8_percent_encode(segment, SEGMENT).to_string()
}

enum Disposition {
    Success,
    Retryable,
    Fatal(GatewayError),
}

fn classify_status(status: StatusCode) -> Disposition {
    match status.as_u16() {
        200..=299 => Disposition::Success,
        401 | 403 => Disposition::Fatal(GatewayError::Auth(status.as_u16())),
        404 | 410 => Disposition::Fatal(GatewayError::Gone(status.as_u16())),
        429 | 500..=599 => Disposition::Retryable,
        300..=399 => Disposition::Fatal(GatewayError::BadResponse(format!(
            "redirect (HTTP {status}) not followed"
        ))),
        _ => Disposition::Fatal(GatewayError::BadResponse(format!("HTTP {status}"))),
    }
}

/// Auth failures are never retried; they get a counter and a loud log.
fn note_auth(err: GatewayError) -> GatewayError {
    if let GatewayError::Auth(status) = err {
        metrics::counter!("gateway_auth_failures_total").increment(1);
        tracing::error!(
            status,
            "OCR gateway rejected our credentials: check the host clock (NTP; the gateway \
             allows ±120 s), that the egress IP is whitelisted, the API key and secret, \
             OCR_GATEWAY_SIGN_BASE_PATH, and OCR_GATEWAY_BASIC_AUTH if a proxy asks for it"
        );
    }
    err
}

fn outcome_for_status(status: StatusCode) -> &'static str {
    match status.as_u16() {
        200..=299 => "ok",
        401 | 403 => "auth_failed",
        300..=399 => "redirect",
        400..=499 => "http_4xx",
        _ => "http_5xx",
    }
}

fn outcome_for_error(err: &reqwest::Error) -> &'static str {
    if err.is_timeout() {
        "timeout"
    } else {
        "network"
    }
}

fn record_call(endpoint: Endpoint, outcome: &'static str, started: Instant) {
    metrics::counter!("gateway_requests_total", "endpoint" => endpoint.as_str(), "outcome" => outcome)
        .increment(1);
    metrics::histogram!("gateway_request_duration_seconds", "endpoint" => endpoint.as_str())
        .record(started.elapsed().as_secs_f64());
}

/// Error text without URLs (they would only repeat our own base URL).
fn describe(err: &reqwest::Error) -> String {
    let kind = if err.is_timeout() {
        "timeout"
    } else if err.is_connect() {
        "connect"
    } else if err.is_body() || err.is_decode() {
        "body"
    } else {
        "request"
    };
    let mut source = std::error::Error::source(err);
    let mut detail = String::new();
    while let Some(s) = source {
        detail = s.to_string();
        source = s.source();
    }
    if detail.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind}: {detail}")
    }
}

const MAX_TRACE_ID_LEN: usize = 128;

/// `projectId=<id>` for the calls the doc marks it required on (SSE status,
/// progress, download). It comes from the upload response; without one the
/// parameter is left out and the gateway decides.
fn project_query(project_id: Option<&str>) -> Vec<(&'static str, String)> {
    project_id
        .map(|id| vec![("projectId", id.to_owned())])
        .unwrap_or_default()
}

fn parse_upload(body: &Value) -> Result<UploadAccepted, GatewayError> {
    let trace_id = body
        .get("traceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| GatewayError::BadResponse("upload response lacks traceId".into()))?;
    if trace_id.len() > MAX_TRACE_ID_LEN
        || !trace_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(GatewayError::BadResponse(
            "upload response has a malformed traceId".into(),
        ));
    }
    let project_id = match body.get("projectId") {
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::String(s)) if !s.is_empty() => Some(s.chars().take(64).collect()),
        _ => None,
    };
    Ok(UploadAccepted {
        project_id,
        trace_id: trace_id.to_owned(),
    })
}

/// Status from an SSE event: `data` as a bare value or a JSON object with a
/// `status` field; failing that, a custom event name.
fn status_of_event(event: &str, data: &str) -> Option<String> {
    let data = data.trim();
    if data.starts_with('{') {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(data) {
            return obj
                .get("status")
                .or_else(|| obj.get("state"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
    }
    if !data.is_empty() {
        return Some(data.trim_matches('"').to_owned());
    }
    (!event.is_empty() && event != "message").then(|| event.to_owned())
}

fn parse_deliveries(body: Value) -> Result<Vec<WebhookDelivery>, GatewayError> {
    let items = match body {
        Value::Array(items) => items,
        Value::Object(mut obj) => ["content", "data", "items", "deliveries"]
            .iter()
            .find_map(|k| match obj.remove(*k) {
                Some(Value::Array(items)) => Some(items),
                _ => None,
            })
            .ok_or_else(|| GatewayError::BadResponse("delivery listing has no items".into()))?,
        _ => return Err(GatewayError::BadResponse("delivery listing shape".into())),
    };
    items
        .into_iter()
        .map(|item| {
            serde_json::from_value(item)
                .map_err(|e| GatewayError::BadResponse(format!("delivery entry: {e}")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn upload_parsing() {
        let ok = parse_upload(&json!({"projectId": 1, "traceId": "A6GR70wnjSr3o"})).unwrap();
        assert_eq!(ok.trace_id, "A6GR70wnjSr3o");
        assert_eq!(ok.project_id.as_deref(), Some("1"));
        assert!(matches!(
            parse_upload(&json!({"projectId": 1})),
            Err(GatewayError::BadResponse(_))
        ));
        assert!(matches!(
            parse_upload(&json!({"traceId": "../../admin"})),
            Err(GatewayError::BadResponse(_))
        ));
    }

    #[test]
    fn sse_status_forms() {
        assert_eq!(
            status_of_event("", "OCR_SUCCESS").as_deref(),
            Some("OCR_SUCCESS")
        );
        assert_eq!(
            status_of_event("message", r#"{"status":"QUEUED","traceId":"x"}"#).as_deref(),
            Some("QUEUED")
        );
        assert_eq!(
            status_of_event("", "\"PDF_PROCESSING\"").as_deref(),
            Some("PDF_PROCESSING")
        );
        assert_eq!(
            status_of_event("OCR_PROCESSING", "").as_deref(),
            Some("OCR_PROCESSING")
        );
        assert_eq!(status_of_event("message", ""), None);
    }

    #[test]
    fn progress_parses_all_documented_fields() {
        let p: Progress = serde_json::from_value(json!({
            "status": "OCR_PROCESSING", "estimatedTime": 42,
            "totalPages": 12, "processedPages": "5", "queuedPages": 4, "processingPages": 3,
            "unknownField": true
        }))
        .unwrap();
        assert_eq!(p.status.as_deref(), Some("OCR_PROCESSING"));
        assert_eq!(p.estimated_time, Some(json!(42)));
        assert_eq!(
            (
                p.total_pages,
                p.processed_pages,
                p.queued_pages,
                p.processing_pages
            ),
            (Some(12), Some(5), Some(4), Some(3))
        );
        let empty: Progress = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty, Progress::default());
    }

    #[test]
    fn delivery_listing_shapes() {
        let entry = json!({"eventId": "e1", "status": "EXHAUSTED", "attemptCount": 5,
                           "lastResponseStatus": 500, "lastError": "timeout"});
        for body in [json!({"content": [entry.clone()]}), json!([entry.clone()])] {
            let list = parse_deliveries(body).unwrap();
            assert_eq!(list[0].event_id, "e1");
            assert_eq!(list[0].status, "EXHAUSTED");
            assert_eq!(list[0].attempt_count, Some(5));
            assert_eq!(list[0].last_response_status, Some(500));
        }
    }

    #[test]
    fn backoff_is_capped() {
        let policy = RetryPolicy::default();
        for retry in 1..10 {
            assert!(policy.delay(retry) <= policy.max_delay);
        }
    }

    #[test]
    fn trace_segment_cannot_escape_path() {
        assert_eq!(encode_segment("a/../b?x"), "a%2F%2E%2E%2Fb%3Fx");
        assert_eq!(encode_segment("A6GR-70_wn~j"), "A6GR-70_wn~j");
        assert_eq!(encode_segment(".."), "%2E%2E");
    }
}
