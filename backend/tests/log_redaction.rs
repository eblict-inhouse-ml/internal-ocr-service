//! Task 3.3: sensitive headers never reach the logs.
//!
//! Kept as the only test in its binary: `tracing` caches callsite interest
//! process-wide, so a thread-local capture subscriber is unreliable while
//! other tests log on other threads.
#![allow(clippy::unwrap_used)]

mod support;

use axum::{body::Body, http::Request};
use ocr_backend::http;
use support::{capture_logs, dead_pool, send, state};

#[tokio::test]
async fn sensitive_headers_never_logged() {
    let (logs, _guard) = capture_logs();
    let router = http::router(state(dead_pool()));
    let req = Request::get("/healthz")
        .header("cookie", "__Host-ocr_session=cookie-value-must-not-leak")
        .header("x-api-key", "api-key-must-not-leak")
        .header("x-signature", "signature-must-not-leak")
        .header("x-csrf-token", "csrf-must-not-leak")
        .header("authorization", "Bearer bearer-must-not-leak")
        .header("user-agent", "integration-test-agent")
        .body(Body::empty())
        .unwrap();
    let resp = send(&router, req).await;
    let id = resp.header("x-request-id").unwrap().to_owned();
    let output = logs.contents();

    assert!(
        output.contains("integration-test-agent"),
        "headers are logged at debug: {output}"
    );
    assert!(output.contains("[REDACTED]"));
    for secret in [
        "cookie-value-must-not-leak",
        "api-key-must-not-leak",
        "signature-must-not-leak",
        "csrf-must-not-leak",
        "bearer-must-not-leak",
    ] {
        assert!(!output.contains(secret), "{secret} leaked into logs");
    }
    let lines: Vec<&str> = output.lines().collect();
    assert!(lines.len() >= 2);
    for line in lines {
        assert!(line.contains(&id), "log line lacks the request ID: {line}");
    }
}
