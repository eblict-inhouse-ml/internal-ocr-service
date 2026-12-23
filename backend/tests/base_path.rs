//! `OCR_BASE_PATH`: the whole API lives under the prefix (as behind the shared gateway at
//! /intOCR), nothing answers outside it, and machine signatures cover the prefixed path.
#![allow(clippy::unwrap_used)]

mod support;

use axum::http::{Method, StatusCode};
use ocr_backend::{
    auth::clients::{self, Admin},
    config::MasterKey,
};
use secrecy::ExposeSecret as _;
use serde_json::json;
use sqlx::PgPool;
use support::web::*;

#[sqlx::test]
async fn everything_is_under_the_prefix(pool: PgPool) {
    let app = app(&pool, &[("OCR_BASE_PATH", "/intOCR")]).await;
    seed(&app, "alice", "user").await;

    let r = Browser::default().get(&app, "/intOCR/healthz").await;
    assert_eq!(
        (r.status, r.json()),
        (StatusCode::OK, json!({"status": "ok"}))
    );
    assert_eq!(
        Browser::default().get(&app, "/intOCR/readyz").await.status,
        StatusCode::OK
    );
    assert_eq!(
        Browser::default()
            .get(&app, "/intOCR/api/web/config")
            .await
            .status,
        StatusCode::OK
    );
    // Outside the prefix there is nothing (uniform 404, no framework text).
    for path in [
        "/healthz",
        "/api/web/config",
        "/api/v1/jobs",
        "/intOCRx/healthz",
        "/other/healthz",
    ] {
        let r = Browser::default().get(&app, path).await;
        assert_eq!(
            (r.status, r.json()["code"].clone()),
            (StatusCode::NOT_FOUND, json!("NOT_FOUND")),
            "{path}"
        );
    }

    // A browser session works under the prefix, cookie unchanged (__Host-, Path=/).
    let r = Browser::default()
        .post(
            &app,
            "/intOCR/api/web/auth/login",
            json!({"username": "alice", "password": PW}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let cookie = r
        .headers
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        cookie.starts_with("__Host-ocr_session=") && cookie.contains("Path=/;")
            || cookie.ends_with("Path=/"),
        "{cookie}"
    );
    let b = Browser {
        cookie: cookie_of(&r),
        csrf: None,
    };
    assert_eq!(
        b.get(&app, "/intOCR/api/web/session").await.status,
        StatusCode::OK
    );
    assert_eq!(
        b.get(&app, "/api/web/session").await.status,
        StatusCode::NOT_FOUND
    );
    let _ = Method::GET;
}

#[sqlx::test]
async fn machine_signatures_cover_the_prefixed_path(pool: PgPool) {
    let app = app(&pool, &[("OCR_BASE_PATH", "/intOCR")]).await;
    let admin = Admin {
        user_id: support::test_user(&pool, "root").await,
        source_ip: None,
    };
    let issued = clients::create(
        &pool,
        &MasterKey::from_bytes([7; 32]),
        &admin,
        "c",
        &[],
        600,
    )
    .await
    .unwrap();
    let (id, secret) = (
        issued.client.client_id.clone(),
        issued.secret.expose_secret().to_owned(),
    );

    // Signed for the path as the client sent it, prefix included.
    let ok = support::signed_request(
        &id,
        &secret,
        "GET",
        "/intOCR/api/v1/jobs?limit=5",
        None,
        vec![],
    );
    let r = support::send(&app.router, ok).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // The same signature does not verify if the request claims a different path.
    let mut wrong = support::signed_request(&id, &secret, "GET", "/api/v1/jobs", None, vec![]);
    *wrong.uri_mut() = "/intOCR/api/v1/jobs".parse().unwrap();
    assert_eq!(
        support::send(&app.router, wrong).await.status,
        StatusCode::UNAUTHORIZED
    );
}
