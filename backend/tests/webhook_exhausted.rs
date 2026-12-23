//! Task 12.4 / spec "Exhausted delivery detected": the monitor's gauges, its warn-once
//! log line, and the admin view. The only test in its binary: it asserts on log output,
//! and tracing's callsite state is process-wide, so concurrent tests would race the capture.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::OnceLock;

use axum::http::StatusCode;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use ocr_backend::webhooks::monitor::Monitor;
use serde_json::json;
use sqlx::PgPool;
use support::web::*;
use tracing::instrument::WithSubscriber as _;

fn recorder() -> &'static PrometheusHandle {
    static HANDLE: OnceLock<PrometheusHandle> = OnceLock::new();
    HANDLE.get_or_init(|| PrometheusBuilder::new().install_recorder().unwrap())
}

fn listing() -> serde_json::Value {
    json!({"content": [
        {"eventId": "evt-dead", "status": "EXHAUSTED", "attemptCount": 8, "lastResponseStatus": 503, "lastError": "connection refused"},
        {"eventId": "evt-fine", "status": "DELIVERED", "attemptCount": 1, "lastResponseStatus": 200},
        {"eventId": "evt-retry", "status": "FAILED", "attemptCount": 2, "lastResponseStatus": 500, "lastError": "HTTP 500"},
    ], "totalElements": 3})
}

fn gauge(text: &str, status: &str) -> Option<f64> {
    text.lines()
        .find(|l| l.starts_with(&format!("webhook_deliveries{{status=\"{status}\"}}")))
        .and_then(|l| l.rsplit(' ').next()?.parse().ok())
}

/// Spec "Exhausted delivery detected" and "Admin views deliveries".
#[sqlx::test]
async fn exhausted_delivery_is_detected_logged_once_and_shown_to_admins(pool: PgPool) {
    let handle = recorder();
    let (logs, dispatch) = support::log_dispatch();
    let app = app(&pool, &[("OCR_WEBHOOK_ENABLED", "true")]).await;
    app._fake.script(|s| s.deliveries = Some(listing()));
    seed(&app, "root", "admin").await;
    let admin = sign_in(&app, "root").await;

    let mut monitor = Monitor::default();
    let ok = async {
        let first = monitor.poll(&app.state).await;
        let second = monitor.poll(&app.state).await;
        first && second
    }
    .with_subscriber(dispatch)
    .await;
    assert!(ok);

    let text = handle.render();
    assert_eq!(gauge(&text, "EXHAUSTED"), Some(1.0), "{text}");
    assert_eq!(gauge(&text, "FAILED"), Some(1.0));
    assert_eq!(gauge(&text, "DELIVERED"), Some(1.0));

    let captured = logs.contents();
    assert_eq!(
        captured.matches("webhook delivery exhausted").count(),
        1,
        "warned once for two polls: {captured}"
    );
    assert!(
        captured.contains("evt-dead") && captured.contains("\"level\":\"WARN\""),
        "{captured}"
    );
    assert!(!captured.contains("evt-fine"));

    let r = admin.get(&app, "/api/web/admin/webhook-deliveries").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["enabled"], true);
    let rows = j["snapshot"]["deliveries"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["eventId"], "evt-dead");
    assert_eq!(rows[0]["status"], "EXHAUSTED");
    assert_eq!(rows[0]["attemptCount"], 8);
    assert_eq!(rows[0]["lastResponseStatus"], 503);
    assert_eq!(rows[0]["lastError"], "connection refused");
    assert!(j["snapshot"]["fetchedAt"].is_string() && j["snapshot"]["error"].is_null());

    // Deliveries recover: the gauge returns to zero.
    app._fake.script(|s| {
        s.deliveries = Some(json!({"content": [{"eventId": "evt-dead", "status": "DELIVERED"}]}))
    });
    assert!(monitor.poll(&app.state).await);
    let text = handle.render();
    assert_eq!(
        (gauge(&text, "EXHAUSTED"), gauge(&text, "FAILED")),
        (Some(0.0), Some(0.0))
    );
}
