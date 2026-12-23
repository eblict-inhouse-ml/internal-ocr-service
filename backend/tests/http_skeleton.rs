//! Task 3.3: request ID echo and uniform 404/405/413 bodies (redaction: log_redaction.rs).
#![allow(clippy::unwrap_used)]

mod support;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use ocr_backend::http;
use support::{dead_pool, get, send, state};

#[tokio::test]
async fn request_id_generated_and_echoed() {
    let router = http::router(state(dead_pool()));
    let req = Request::get("/healthz")
        .header("x-request-id", "client-chosen-id")
        .body(Body::empty())
        .unwrap();
    let resp = send(&router, req).await;
    assert_eq!(resp.status, StatusCode::OK);
    let id = resp.header("x-request-id").unwrap();
    assert_ne!(
        id, "client-chosen-id",
        "inbound request IDs are not trusted"
    );
    let parsed = uuid::Uuid::parse_str(id).unwrap();
    assert_eq!(parsed.get_version_num(), 7);
}

#[tokio::test]
async fn unknown_route_gets_uniform_404() {
    let router = http::router(state(dead_pool()));
    let resp = get(&router, "/does/not/exist").await;
    assert_eq!(resp.status, StatusCode::NOT_FOUND);
    assert_eq!(resp.header("content-type"), Some("application/json"));
    let json = resp.json();
    assert_eq!(json["code"], "NOT_FOUND");
    assert_eq!(json["message"], "Not found.");
    assert_eq!(
        json["requestId"].as_str(),
        resp.header("x-request-id"),
        "body and header carry the same request ID"
    );
    assert_eq!(json.as_object().unwrap().len(), 3);
    assert!(resp.header("server").is_none());
    assert!(!resp.text().to_lowercase().contains("axum"));
}

#[tokio::test]
async fn wrong_method_gets_uniform_405() {
    let router = http::router(state(dead_pool()));
    let resp = send(
        &router,
        Request::delete("/healthz").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(resp.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.json()["code"], "METHOD_NOT_ALLOWED");
    assert!(resp.header("allow").is_some());
}

#[tokio::test]
async fn oversized_body_gets_uniform_413() {
    let router = http::router(state(dead_pool()));
    let limit = support::test_config(&[]).http.body_limit_bytes;
    let req = Request::post("/healthz")
        .header("content-length", (limit + 1).to_string())
        .body(Body::from(vec![0u8; limit + 1]))
        .unwrap();
    let resp = send(&router, req).await;
    assert_eq!(resp.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(resp.json()["code"], "PAYLOAD_TOO_LARGE");
}
