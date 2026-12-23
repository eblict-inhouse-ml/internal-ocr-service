//! Task 9.6: the machine API end to end — signed submit → status stream →
//! download against the fake gateway, with the tracker running.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use fake_gateway::{Endpoint, FakeGateway, FakeGatewayConfig};
use futures::StreamExt as _;
use ocr_backend::{
    auth::clients::{self, Admin},
    config::MasterKey,
    http,
    jobs::tracker::{Tracker, TrackerSettings},
};
use secrecy::ExposeSecret as _;
use sqlx::PgPool;
use support::{fixture, multipart_file, signed_request, MULTIPART_BOUNDARY};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

const MULTIPART: &str = "multipart/form-data; boundary=ocr-support-boundary-41c9";

#[test]
fn boundary_constant_matches() {
    assert!(MULTIPART.ends_with(MULTIPART_BOUNDARY));
}

#[sqlx::test]
async fn signed_submit_stream_and_download(pool: PgPool) {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let state = support::gateway_state(&pool, &[], &fake.base_url(), fake.config());
    let admin = Admin {
        user_id: support::test_user(&pool, "root").await,
        source_ip: None,
    };
    let issued = clients::create(
        &pool,
        &MasterKey::from_bytes([7; 32]),
        &admin,
        "billing",
        &[],
        600,
    )
    .await
    .unwrap();
    let (cid, secret) = (
        issued.client.client_id.clone(),
        issued.secret.expose_secret().to_owned(),
    );
    let router = http::router(state.clone());
    let shutdown = CancellationToken::new();
    let settings = TrackerSettings {
        sweep_every: Duration::from_millis(100),
        poll_interval: Duration::from_millis(50),
        ..TrackerSettings::from_config(&state.config)
    };
    let tracker = Tracker::new(state.clone(), settings).spawn(shutdown.clone());
    ocr_backend::jobs::fanout::start_listener(
        pool.clone(),
        state.job_updates.clone(),
        shutdown.clone(),
    )
    .await;

    // Submit.
    let req = signed_request(
        &cid,
        &secret,
        "POST",
        "/api/v1/jobs",
        Some(MULTIPART),
        multipart_file("report.pdf", &fixture("pdf-6-pages.pdf")),
    );
    let resp = support::send(&router, req).await;
    assert_eq!(resp.status, StatusCode::ACCEPTED, "{}", resp.text());
    let id = resp.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(resp.json()["pages"], 6);

    // Status stream (signed GET) until the terminal event.
    let req = signed_request(
        &cid,
        &secret,
        "GET",
        &format!("/api/v1/jobs/{id}/events"),
        None,
        vec![],
    );
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut body = resp.into_body().into_data_stream();
    let mut statuses = Vec::new();
    let mut buf = String::new();
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(10), body.next())
        .await
        .unwrap()
    {
        buf.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        while let Some(end) = buf.find("\n\n") {
            let frame: String = buf.drain(..end + 2).collect();
            if let Some(data) = frame.lines().find_map(|l| l.strip_prefix("data:")) {
                let v: serde_json::Value = serde_json::from_str(data.trim()).unwrap();
                assert!(v.get("traceId").is_none());
                statuses.push(v["status"].as_str().unwrap().to_owned());
            }
        }
    }
    assert_eq!(
        statuses.last().map(String::as_str),
        Some("completed"),
        "{statuses:?}"
    );

    // Read and list.
    let resp = support::send(
        &router,
        signed_request(
            &cid,
            &secret,
            "GET",
            &format!("/api/v1/jobs/{id}"),
            None,
            vec![],
        ),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(resp.json()["status"], "completed");
    let resp = support::send(
        &router,
        signed_request(&cid, &secret, "GET", "/api/v1/jobs?limit=10", None, vec![]),
    )
    .await;
    assert_eq!(resp.json()["jobs"].as_array().unwrap().len(), 1);

    // Download both formats; no second upload.
    for (fmt, ct) in [
        ("txt", "text/plain; charset=utf-8"),
        (
            "docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
    ] {
        let uri = format!("/api/v1/jobs/{id}/result?format={fmt}");
        let resp = support::send(
            &router,
            signed_request(&cid, &secret, "GET", &uri, None, vec![]),
        )
        .await;
        assert_eq!(resp.status, StatusCode::OK, "{fmt}");
        assert_eq!(resp.header("content-type"), Some(ct));
        assert!(resp.text().starts_with("OCR result for "));
    }
    assert_eq!(fake.calls_to(Endpoint::Upload), 1);

    // Audit: the client is the actor.
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT action, actor_kind, actor_id FROM audit_log WHERE action LIKE 'job.%' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let actions: Vec<_> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(actions, ["job.submit", "job.download", "job.download"]);
    assert!(rows
        .iter()
        .all(|r| r.1 == "client" && r.2.as_deref() == Some(cid.as_str())));

    shutdown.cancel();
    tracker.await.unwrap();
}

/// Spec "Cookie not accepted" and "Cross-tenant access attempt".
#[sqlx::test]
async fn cookie_alone_is_401_and_other_clients_see_404(pool: PgPool) {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let state = support::gateway_state(&pool, &[], &fake.base_url(), fake.config());
    let router = http::router(state.clone());
    let admin = Admin {
        user_id: support::test_user(&pool, "root").await,
        source_ip: None,
    };
    let key = MasterKey::from_bytes([7; 32]);
    let a = clients::create(&pool, &key, &admin, "a", &[], 600)
        .await
        .unwrap();
    let b = clients::create(&pool, &key, &admin, "b", &[], 600)
        .await
        .unwrap();

    for (method, uri) in [
        ("GET", "/api/v1/jobs"),
        ("POST", "/api/v1/jobs"),
        ("GET", "/api/v1/jobs/x/events"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("cookie", "__Host-ocr_session=valid-looking-token")
            .body(Body::empty())
            .unwrap();
        let resp = support::send(&router, req).await;
        assert_eq!(resp.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        assert_eq!(resp.json()["code"], "UNAUTHORIZED");
    }

    let sub = signed_request(
        &a.client.client_id,
        a.secret.expose_secret(),
        "POST",
        "/api/v1/jobs",
        Some(MULTIPART),
        multipart_file("a.png", &fixture("image.png")),
    );
    let id = support::send(&router, sub).await.json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for path in [
        format!("/api/v1/jobs/{id}"),
        format!("/api/v1/jobs/{id}/events"),
        format!("/api/v1/jobs/{id}/result"),
    ] {
        let req = signed_request(
            &b.client.client_id,
            b.secret.expose_secret(),
            "GET",
            &path,
            None,
            vec![],
        );
        let resp = support::send(&router, req).await;
        assert_eq!(resp.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(resp.json()["code"], "JOB_NOT_FOUND");
    }
}
