//! Task 3.4: liveness, readiness, and the separate metrics listener.
#![allow(clippy::unwrap_used)]

mod support;

use axum::http::StatusCode;
use ocr_backend::{http, ops};
use sqlx::PgPool;
use support::{dead_pool, get, state};

#[tokio::test]
async fn database_down_liveness_ok_readiness_unavailable() {
    let router = http::router(state(dead_pool()));

    let live = get(&router, "/healthz").await;
    assert_eq!(live.status, StatusCode::OK);
    assert_eq!(live.json(), serde_json::json!({"status": "ok"}));

    let ready = get(&router, "/readyz").await;
    assert_eq!(ready.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(ready.json(), serde_json::json!({"status": "unavailable"}));
}

#[sqlx::test(migrations = false)]
async fn database_up_readiness_ok(pool: PgPool) {
    let router = http::router(state(pool));
    let ready = get(&router, "/readyz").await;
    assert_eq!(ready.status, StatusCode::OK);
    assert_eq!(ready.json(), serde_json::json!({"status": "ok"}));
}

#[tokio::test]
async fn metrics_absent_from_api_listener() {
    let router = http::router(state(dead_pool()));
    let resp = get(&router, "/metrics").await;
    assert_eq!(resp.status, StatusCode::NOT_FOUND);
    assert_eq!(resp.json()["code"], "NOT_FOUND");
}

#[tokio::test]
async fn metrics_listener_reports_requests_by_route_template() {
    let handle = ops::metrics::install();
    let api = http::router(state(dead_pool()));
    assert_eq!(get(&api, "/healthz").await.status, StatusCode::OK);
    assert_eq!(
        get(&api, "/no-such-route-123").await.status,
        StatusCode::NOT_FOUND
    );

    let metrics = ops::metrics::router(handle);
    let resp = get(&metrics, "/metrics").await;
    assert_eq!(resp.status, StatusCode::OK);
    let text = resp.text();
    assert!(text.contains("http_requests_total"), "{text}");
    assert!(text.contains("http_request_duration_seconds_bucket"));
    assert!(text.contains(r#"route="/healthz""#));
    assert!(text.contains(r#"route="unmatched""#));
    assert!(
        !text.contains("no-such-route-123"),
        "raw paths never become labels"
    );
}

/// The container health probe: 200 only from a live /readyz.
#[sqlx::test]
async fn healthcheck_probe(pool: sqlx::PgPool) {
    let state = support::state(pool);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = ocr_backend::http::router(state)
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    assert!(ocr_backend::ops::health::probe(port, "/readyz").await);
    assert!(ocr_backend::ops::health::probe(port, "/healthz").await);
    assert!(
        !ocr_backend::ops::health::probe(port, "/nope").await,
        "404 is not healthy"
    );
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    assert!(!ocr_backend::ops::health::probe(closed, "/readyz").await);
}
