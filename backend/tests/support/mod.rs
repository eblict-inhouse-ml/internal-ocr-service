//! Shared helpers for integration tests.
#![allow(dead_code, clippy::unwrap_used)]

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use ocr_backend::{app::AppState, config::Config};
use sqlx::{postgres::PgPoolOptions, PgPool};
pub mod web;

use tower::ServiceExt;

/// Dummy values only; real credentials never appear in tests.
pub fn test_vars() -> HashMap<String, String> {
    [
        ("PUBLIC_ORIGIN", "https://ocr.test"),
        ("DATABASE_URL", "postgres://test@127.0.0.1:1/test"),
        ("OCR_GATEWAY_API_KEY", "test-gateway-key-0001"),
        ("OCR_GATEWAY_API_SECRET", "test-gateway-secret-0001"),
        // base64 of 32 bytes of 0x07
        (
            "APP_MASTER_KEY",
            "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=",
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

pub fn test_config(overrides: &[(&str, &str)]) -> Config {
    let mut vars = test_vars();
    for (k, v) in overrides {
        vars.insert((*k).to_owned(), (*v).to_owned());
    }
    Config::from_lookup(&|name| vars.get(name).cloned()).unwrap()
}

/// A pool pointing at a closed port: every query fails fast.
pub fn dead_pool() -> PgPool {
    PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(500))
        .connect_lazy("postgres://test:test@127.0.0.1:1/none")
        .unwrap()
}

pub fn state(db: PgPool) -> AppState {
    AppState::new(Arc::new(test_config(&[])), db).unwrap()
}

pub struct TestResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl TestResponse {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

pub async fn send(router: &Router, req: Request<Body>) -> TestResponse {
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    TestResponse {
        status,
        headers,
        body,
    }
}

pub async fn get(router: &Router, uri: &str) -> TestResponse {
    send(router, Request::get(uri).body(Body::empty()).unwrap()).await
}

/// Collects log output in memory, for redaction assertions.
#[derive(Clone, Default)]
pub struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl LogCapture {
    pub fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Installs a JSON subscriber at DEBUG for the current thread.
pub fn capture_logs() -> (LogCapture, tracing::subscriber::DefaultGuard) {
    let capture = LogCapture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .with_current_span(true)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    (capture, guard)
}

pub const MULTIPART_BOUNDARY: &str = "ocr-support-boundary-41c9";

/// A multipart body holding one `file` part.
pub fn multipart_file(filename: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; \
         filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(format!("\r\n--{MULTIPART_BOUNDARY}--\r\n").as_bytes());
    out
}

/// A multipart body holding a `file` part followed by an `isHandWritten` part
/// with `flag` as its value (change add-handwritten-flag).
pub fn multipart_handwritten(filename: &str, data: &[u8], flag: &str) -> Vec<u8> {
    let mut out = multipart_file(filename, data);
    let closing = format!("--{MULTIPART_BOUNDARY}--\r\n");
    out.truncate(out.len() - closing.len());
    out.extend_from_slice(
        format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"isHandWritten\"\r\n\r\n\
             {flag}\r\n{closing}"
        )
        .as_bytes(),
    );
    out
}

pub fn multipart_post(uri: &str, body: Vec<u8>) -> Request<Body> {
    Request::post(uri)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap()
}

/// A file from `tests/fixtures/`.
pub fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// App state whose gateway client points at a fake gateway (`base_url`),
/// with that fake's credentials and fast retries.
pub fn gateway_state(
    pool: &PgPool,
    overrides: &[(&str, &str)],
    base_url: &str,
    fake: &fake_gateway::FakeGatewayConfig,
) -> AppState {
    let mut config = test_config(overrides);
    config.gateway.base_url = url::Url::parse(base_url).unwrap();
    config.gateway.api_key = secrecy::SecretString::from(fake.api_key.clone());
    config.gateway.api_secret = secrecy::SecretString::from(fake.api_secret.clone());
    config.gateway.sign_base_path = fake.sign_base_path;
    config.gateway.upload_timeout = Duration::from_secs(5);
    let gateway = ocr_backend::gateway::GatewayClient::new(&config.gateway)
        .unwrap()
        .with_retry_policy(ocr_backend::gateway::RetryPolicy {
            attempts: 3,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(40),
        });
    AppState::new(Arc::new(config), pool.clone())
        .unwrap()
        .with_gateway(gateway)
}

/// Inserts a `user`-role account (dummy hash) and returns its ID.
pub async fn test_user(pool: &PgPool, username: &str) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, role) VALUES ($1, $2, '$argon2id$x', 'user')",
    )
    .bind(id)
    .bind(username)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Like [`capture_logs`], but as a dispatcher to attach to a future with
/// `tracing::instrument::WithSubscriber`, so capture follows the future across
/// runtime worker threads.
pub fn log_dispatch() -> (LogCapture, tracing::Dispatch) {
    let capture = LogCapture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .with_current_span(true)
        .with_writer(move || writer.clone())
        .finish();
    (capture, tracing::Dispatch::new(subscriber))
}

/// A machine-signed request (canonical v1), as an integrator would send it.
pub fn signed_request(
    client_id: &str,
    secret: &str,
    method: &str,
    uri: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> Request<Body> {
    use ocr_backend::auth::machine::{canonical_string, sha256_hex, sign};
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    let ts = chrono::Utc::now().timestamp();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let hash = sha256_hex(&body);
    let sig = sign(
        secret,
        &canonical_string(ts, &nonce, method, path, query, &hash),
    );
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-client-id", client_id)
        .header("x-timestamp", ts.to_string())
        .header("x-nonce", nonce)
        .header("x-content-sha256", hash)
        .header("x-signature", sig);
    if let Some(ct) = content_type {
        req = req.header("content-type", ct);
    }
    let mut req = req.body(Body::from(body)).unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        "10.20.1.5:5000".parse::<std::net::SocketAddr>().unwrap(),
    ));
    req
}
