//! Scriptable stand-in for the OCR Gateway V3.0, for integration and e2e tests.
//!
//! It encodes our assumptions about the upstream API in one place (design,
//! "Missing upstream doc tables"): endpoint paths, the signing scheme, response
//! shapes. Every request must carry a valid `X-API-KEY` / `X-TIMESTAMP` /
//! `X-SIGNATURE` within the ±120 s window, or it gets 401. Signature checks are
//! implemented here independently of the backend's signer. With `basic_auth`
//! set, it first demands HTTP Basic auth the way an nginx `auth_basic` proxy in
//! front of the gateway does (401 with `WWW-Authenticate: Basic`).
//!
//! Query parameters the doc marks required get a 400 when missing or invalid:
//! `projectId` on SSE status, progress and download; `outputFileType`
//! (`txt`|`docx`, name configurable) and `layoutAlgorithm` (`1`|`2`) on download.
//! The optional `isHandWritten` on SSE status gets a 400 for any value but
//! `true`: the backend sends it only for handwritten jobs, and never `false`.
#![allow(clippy::unwrap_used)] // test harness: a poisoned lock should panic loudly

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Body,
    extract::{Multipart, Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use futures::stream::{self, Stream, StreamExt};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

/// Upstream endpoints, used to script and inspect calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endpoint {
    Upload,
    SseStatus,
    Progress,
    Download,
    WebhookDeliveries,
}

#[derive(Debug, Clone)]
pub struct FakeGatewayConfig {
    pub api_key: String,
    pub api_secret: String,
    /// Path prefix the API is served under, e.g. `/dev` (empty for none).
    pub base_path: String,
    /// Whether clients sign the full path including `base_path`.
    pub sign_base_path: bool,
    pub clock_window_secs: i64,
    /// `username:password` a fronting proxy demands via HTTP Basic auth.
    pub basic_auth: Option<String>,
    /// Download query parameter carrying `txt`/`docx`.
    pub format_param: String,
}

impl Default for FakeGatewayConfig {
    fn default() -> Self {
        Self {
            api_key: "fake-gateway-key".into(),
            api_secret: "fake-gateway-secret".into(),
            base_path: "/dev".into(),
            sign_base_path: false,
            clock_window_secs: 120,
            basic_auth: None,
            format_param: "outputFileType".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum UploadReply {
    Accept {
        project_id: i64,
        trace_id: String,
    },
    /// 200 with a body that lacks `traceId`.
    MissingTraceId,
    Status(u16),
    /// Wait, then reply (simulates a slow gateway).
    Delay(Duration, Box<UploadReply>),
}

#[derive(Debug, Clone)]
pub enum SseStep {
    /// `data: <status>`
    Status(String),
    /// `data: {"status": "<status>"}`
    JsonStatus(String),
    Wait(Duration),
}

#[derive(Debug, Clone)]
pub enum ProgressReply {
    Json(Value),
    Status(u16),
}

#[derive(Debug, Clone)]
pub enum DownloadReply {
    Body(Bytes),
    Status(u16),
    /// Sends `first`, waits for `gate.notify_one()`, then sends `rest`.
    Gated {
        first: Bytes,
        rest: Bytes,
        gate: Arc<Notify>,
    },
}

/// Scripted behavior. Queues are consumed one entry per call; a progress
/// queue keeps answering with its last entry.
#[derive(Debug, Default)]
pub struct Script {
    pub upload: VecDeque<UploadReply>,
    pub sse: HashMap<String, Vec<SseStep>>,
    pub progress: HashMap<String, VecDeque<ProgressReply>>,
    pub download: HashMap<(String, String), DownloadReply>,
    pub deliveries: Option<Value>,
    /// Statuses returned before normal handling, e.g. `[503, 503]` or `[302]`.
    pub fail_next: HashMap<Endpoint, VecDeque<u16>>,
    /// Delay applied before each scripted failure reply.
    pub fail_delay: Option<Duration>,
}

impl Script {
    pub fn fail_next(&mut self, endpoint: Endpoint, statuses: impl IntoIterator<Item = u16>) {
        self.fail_next.entry(endpoint).or_default().extend(statuses);
    }
}

/// One request as the fake saw it.
#[derive(Debug, Clone)]
pub struct Call {
    pub endpoint: Option<Endpoint>,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub authorized: bool,
    /// Whether the request passed the proxy's Basic auth (true when none is set).
    pub basic_auth_ok: bool,
    /// Whether any `Authorization` header was sent.
    pub sent_authorization: bool,
    /// `X-TIMESTAMP` and `X-SIGNATURE` as received.
    pub timestamp: Option<String>,
    pub signature: Option<String>,
    /// Multipart field names (uploads only).
    pub upload_fields: Vec<String>,
    pub upload_bytes: usize,
}

struct Shared {
    config: FakeGatewayConfig,
    script: Mutex<Script>,
    calls: Mutex<Vec<Call>>,
    next_trace: Mutex<u64>,
}

type AppState = Arc<Shared>;

/// A running fake gateway on a loopback port.
pub struct FakeGateway {
    addr: SocketAddr,
    shared: AppState,
    task: JoinHandle<()>,
}

impl FakeGateway {
    pub async fn start(config: FakeGatewayConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::start_on(listener, config).await
    }

    pub async fn start_on(listener: TcpListener, config: FakeGatewayConfig) -> Self {
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new(Shared {
            config,
            script: Mutex::new(Script::default()),
            calls: Mutex::new(Vec::new()),
            next_trace: Mutex::new(0),
        });
        let app = router(shared.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { addr, shared, task }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port><base_path>`
    pub fn base_url(&self) -> String {
        format!("http://{}{}", self.addr, self.shared.config.base_path)
    }

    pub fn config(&self) -> &FakeGatewayConfig {
        &self.shared.config
    }

    pub fn script(&self, edit: impl FnOnce(&mut Script)) {
        edit(&mut self.shared.script.lock().unwrap());
    }

    pub fn calls(&self) -> Vec<Call> {
        self.shared.calls.lock().unwrap().clone()
    }

    pub fn calls_to(&self, endpoint: Endpoint) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.endpoint == Some(endpoint))
            .count()
    }
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The fake's HTTP API, also served by the `fake-gateway` binary.
fn router(shared: AppState) -> Router {
    let api = Router::new()
        .route("/api/ocr/upload", post(upload))
        .route("/api/sse/status/{trace}", get(sse_status))
        .route("/api/ocr/progress/{trace}", get(progress))
        .route("/api/ocr/download/{trace}", get(download))
        .route("/api/notifications/webhooks", get(deliveries))
        .layer(middleware::from_fn_with_state(shared.clone(), authenticate));
    let base = shared.config.base_path.trim_end_matches('/').to_owned();
    let app = if base.is_empty() {
        api
    } else {
        Router::new().nest(&base, api)
    };
    app.with_state(shared)
}

/// Builds the router for a standalone process (`fake-gateway` binary).
pub fn standalone_router(config: FakeGatewayConfig) -> Router {
    router(Arc::new(Shared {
        config,
        script: Mutex::new(Script::default()),
        calls: Mutex::new(Vec::new()),
        next_trace: Mutex::new(0),
    }))
}

fn endpoint_of(path: &str) -> Option<Endpoint> {
    if path.ends_with("/api/ocr/upload") {
        Some(Endpoint::Upload)
    } else if path.contains("/api/sse/status/") {
        Some(Endpoint::SseStatus)
    } else if path.contains("/api/ocr/progress/") {
        Some(Endpoint::Progress)
    } else if path.contains("/api/ocr/download/") {
        Some(Endpoint::Download)
    } else if path.ends_with("/api/notifications/webhooks") {
        Some(Endpoint::WebhookDeliveries)
    } else {
        None
    }
}

fn now_secs() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(i64::MAX)
}

fn signature_ok(config: &FakeGatewayConfig, headers: &HeaderMap, method: &str, path: &str) -> bool {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let (Some(key), Some(ts), Some(sig)) = (
        header("x-api-key"),
        header("x-timestamp"),
        header("x-signature"),
    ) else {
        return false;
    };
    if key != config.api_key {
        return false;
    }
    let Ok(ts_num) = ts.parse::<i64>() else {
        return false;
    };
    if (now_secs() - ts_num).abs() > config.clock_window_secs {
        return false;
    }
    let base = config.base_path.trim_end_matches('/');
    let signed = if config.sign_base_path {
        path.to_owned()
    } else {
        path.strip_prefix(base).unwrap_or(path).to_owned()
    };
    let Ok(expected) = hex::decode(sig) else {
        return false;
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(config.api_secret.as_bytes()).unwrap();
    mac.update(format!("{ts}:{method}:{signed}").as_bytes());
    mac.verify_slice(&expected).is_ok()
}

fn basic_auth_ok(config: &FakeGatewayConfig, headers: &HeaderMap) -> bool {
    let Some(expected) = &config.basic_auth else {
        return true;
    };
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b64| STANDARD.decode(b64.trim()).ok())
        .is_some_and(|decoded| decoded == expected.as_bytes())
}

async fn authenticate(State(shared): State<AppState>, req: Request, next: Next) -> Response {
    // Inside `nest`, the URI has the base path stripped; sign against the full one.
    let path = req
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map_or_else(|| req.uri().path().to_owned(), |u| u.path().to_owned());
    let method = req.method().as_str().to_owned();
    let endpoint = endpoint_of(&path);
    let basic_ok = basic_auth_ok(&shared.config, req.headers());
    let sent_authorization = req.headers().contains_key(header::AUTHORIZATION);
    let authorized = basic_ok && signature_ok(&shared.config, req.headers(), &method, &path);
    let (timestamp, signature) = {
        let header = |name: &str| {
            req.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        (header("x-timestamp"), header("x-signature"))
    };
    shared.calls.lock().unwrap().push(Call {
        endpoint,
        method,
        path,
        query: req.uri().query().map(str::to_owned),
        authorized,
        basic_auth_ok: basic_ok,
        sent_authorization,
        timestamp,
        signature,
        upload_fields: Vec::new(),
        upload_bytes: 0,
    });
    if !basic_ok {
        // What nginx `auth_basic "Realm"` answers, before the gateway sees anything.
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"Realm\"")],
            "<html><body><h1>401 Authorization Required</h1></body></html>",
        )
            .into_response();
    }
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"message": "Invalid or expired signature"})),
        )
            .into_response();
    }
    let (forced, delay) = {
        let mut script = shared.script.lock().unwrap();
        let forced =
            endpoint.and_then(|ep| script.fail_next.get_mut(&ep).and_then(VecDeque::pop_front));
        (forced, script.fail_delay)
    };
    if let Some(code) = forced {
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        return status_reply(code);
    }
    next.run(req).await
}

fn status_reply(code: u16) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if status.is_redirection() {
        return (status, [(header::LOCATION, "/redirected-elsewhere")]).into_response();
    }
    (status, Json(json!({"message": "scripted failure"}))).into_response()
}

async fn upload(State(shared): State<AppState>, mut multipart: Multipart) -> Response {
    let mut fields = Vec::new();
    let mut bytes = 0usize;
    while let Ok(Some(field)) = multipart.next_field().await {
        fields.push(field.name().unwrap_or_default().to_owned());
        bytes += field.bytes().await.map(|b| b.len()).unwrap_or(0);
    }
    if let Some(call) = shared.calls.lock().unwrap().last_mut() {
        call.upload_fields = fields;
        call.upload_bytes = bytes;
    }
    let reply = shared.script.lock().unwrap().upload.pop_front();
    let reply = reply.unwrap_or_else(|| {
        let mut n = shared.next_trace.lock().unwrap();
        *n += 1;
        UploadReply::Accept {
            project_id: 1,
            trace_id: format!("TRACE{:08}", *n),
        }
    });
    upload_reply(reply).await
}

async fn upload_reply(mut reply: UploadReply) -> Response {
    loop {
        match reply {
            UploadReply::Accept {
                project_id,
                trace_id,
            } => {
                return Json(json!({"projectId": project_id, "traceId": trace_id})).into_response()
            }
            UploadReply::MissingTraceId => return Json(json!({"projectId": 1})).into_response(),
            UploadReply::Status(code) => return status_reply(code),
            UploadReply::Delay(wait, next) => {
                tokio::time::sleep(wait).await;
                reply = *next;
            }
        }
    }
}

/// A 400 when `projectId` is missing or empty.
fn missing_project(query: &HashMap<String, String>) -> Option<Response> {
    match query.get("projectId") {
        Some(id) if !id.is_empty() => None,
        _ => Some(bad_request("projectId is required")),
    }
}

/// `isHandWritten` on SSE status: absent or `true` (change add-handwritten-flag,
/// design D5 and D7). Anything else is an encoding regression on our side.
fn bad_handwritten(query: &HashMap<String, String>) -> Option<Response> {
    match query.get("isHandWritten").map(String::as_str) {
        None | Some("true") => None,
        Some(_) => Some(bad_request("isHandWritten must be true when sent")),
    }
}

fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"message": message}))).into_response()
}

async fn sse_status(
    State(shared): State<AppState>,
    Path(trace): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Some(resp) = missing_project(&query).or_else(|| bad_handwritten(&query)) {
        return resp;
    }
    Sse::new(sse_events(&shared, &trace)).into_response()
}

fn sse_events(
    shared: &AppState,
    trace: &str,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    let steps = shared
        .script
        .lock()
        .unwrap()
        .sse
        .get(trace)
        .cloned()
        .unwrap_or_else(|| {
            vec![
                SseStep::Status("OCR_PROCESSING".into()),
                SseStep::Status("OCR_SUCCESS".into()),
            ]
        });
    stream::iter(steps).filter_map(|step| async move {
        match step {
            SseStep::Status(s) => Some(Ok(Event::default().data(s))),
            SseStep::JsonStatus(s) => {
                Some(Ok(Event::default().data(json!({"status": s}).to_string())))
            }
            SseStep::Wait(d) => {
                tokio::time::sleep(d).await;
                None
            }
        }
    })
}

async fn progress(
    State(shared): State<AppState>,
    Path(trace): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Some(resp) = missing_project(&query) {
        return resp;
    }
    let reply = {
        let mut script = shared.script.lock().unwrap();
        let queue = script.progress.entry(trace).or_default();
        if queue.len() > 1 {
            queue.pop_front()
        } else {
            queue.front().cloned()
        }
    };
    match reply {
        Some(ProgressReply::Json(body)) => Json(body).into_response(),
        Some(ProgressReply::Status(code)) => status_reply(code),
        None => Json(json!({
            "status": "OCR_SUCCESS", "estimatedTime": 0,
            "totalPages": 1, "processedPages": 1, "queuedPages": 0, "processingPages": 0
        }))
        .into_response(),
    }
}

async fn download(
    State(shared): State<AppState>,
    Path(trace): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Some(resp) = missing_project(&query) {
        return resp;
    }
    let format = match query.get(&shared.config.format_param).map(String::as_str) {
        Some(f @ ("txt" | "docx")) => f.to_owned(),
        _ => return bad_request("outputFileType must be txt or docx"),
    };
    if !matches!(
        query.get("layoutAlgorithm").map(String::as_str),
        Some("1" | "2")
    ) {
        return bad_request("layoutAlgorithm must be 1 or 2");
    }
    let reply = shared
        .script
        .lock()
        .unwrap()
        .download
        .get(&(trace.clone(), format.clone()))
        .cloned();
    match reply {
        Some(DownloadReply::Body(body)) => body.into_response(),
        Some(DownloadReply::Status(code)) => status_reply(code),
        Some(DownloadReply::Gated { first, rest, gate }) => {
            let chunks = stream::once(async move { Ok::<_, Infallible>(first) }).chain(
                stream::once(async move {
                    gate.notified().await;
                    Ok(rest)
                }),
            );
            Body::from_stream(chunks).into_response()
        }
        None => format!("OCR result for {trace} as {format}\n").into_response(),
    }
}

async fn deliveries(State(shared): State<AppState>) -> Response {
    let body = shared.script.lock().unwrap().deliveries.clone();
    Json(body.unwrap_or_else(|| json!({"content": [], "totalElements": 0}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn status_of(resp: Option<Response>) -> Option<StatusCode> {
        resp.map(|r| r.status())
    }

    #[test]
    fn sse_handwritten_flag_must_be_true_when_present() {
        assert_eq!(
            status_of(bad_handwritten(&query(&[("isHandWritten", "true")]))),
            None
        );
        assert_eq!(
            status_of(bad_handwritten(&query(&[("projectId", "1")]))),
            None
        );
        for value in ["false", "True", "1", ""] {
            assert_eq!(
                status_of(bad_handwritten(&query(&[("isHandWritten", value)]))),
                Some(StatusCode::BAD_REQUEST),
                "{value:?}"
            );
        }
    }
}
