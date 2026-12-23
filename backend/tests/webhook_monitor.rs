//! Task 12.4: webhook-delivery monitor error handling and the disabled view.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::OnceLock;

use axum::http::StatusCode;
use fake_gateway::Endpoint;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use ocr_backend::webhooks::monitor::Monitor;
use serde_json::json;
use sqlx::PgPool;
use support::web::*;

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

#[sqlx::test]
async fn gateway_errors_keep_the_last_listing_and_flag_the_error(pool: PgPool) {
    recorder();
    let app = app(&pool, &[("OCR_WEBHOOK_ENABLED", "true")]).await;
    seed(&app, "root", "admin").await;
    let admin = sign_in(&app, "root").await;

    // Before any poll: empty.
    let j = admin
        .get(&app, "/api/web/admin/webhook-deliveries")
        .await
        .json();
    assert_eq!(j["snapshot"], serde_json::Value::Null);

    app._fake.script(|s| s.deliveries = Some(listing()));
    let mut monitor = Monitor::default();
    assert!(monitor.poll(&app.state).await);
    app._fake
        .script(|s| s.fail_next(Endpoint::WebhookDeliveries, [503, 503, 503, 503]));
    assert!(!monitor.poll(&app.state).await);

    let j = admin
        .get(&app, "/api/web/admin/webhook-deliveries")
        .await
        .json();
    assert_eq!(
        j["snapshot"]["deliveries"].as_array().unwrap().len(),
        3,
        "earlier listing kept"
    );
    assert_eq!(j["snapshot"]["error"], "GATEWAY_UNAVAILABLE");
}

#[sqlx::test]
async fn disabled_webhooks_show_as_such(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "root", "admin").await;
    let admin = sign_in(&app, "root").await;
    let j = admin
        .get(&app, "/api/web/admin/webhook-deliveries")
        .await
        .json();
    assert_eq!(
        (j["enabled"].clone(), j["snapshot"].clone()),
        (json!(false), json!(null))
    );
    seed(&app, "alice", "user").await;
    let user = sign_in(&app, "alice").await;
    assert_eq!(
        user.get(&app, "/api/web/admin/webhook-deliveries")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}
