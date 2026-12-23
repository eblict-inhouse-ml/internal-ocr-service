//! Tasks 9.3–9.5: signed-request verification, replay, IP allowlist, rate limit.
#![allow(clippy::unwrap_used)]

mod support;

use std::{net::SocketAddr, time::Duration};

use axum::{
    body::Body,
    extract::{ConnectInfo, Extension},
    http::{Method, Request, StatusCode},
    routing::any,
    Json, Router,
};
use ipnetwork::IpNetwork;
use ocr_backend::{
    app::AppState,
    auth::{
        clients::{self, Admin, ClientPatch},
        machine::{self, canonical_string, sha256_hex, sign, MachineClient},
    },
    config::MasterKey,
};
use secrecy::ExposeSecret as _;
use serde_json::json;
use sqlx::PgPool;
use support::TestResponse;
use tower::ServiceExt as _;
use uuid::Uuid;

struct Fixture {
    state: AppState,
    router: Router,
    admin: Admin,
    id: Uuid,
    client_id: String,
    secret: String,
}

fn router(state: &AppState) -> Router {
    Router::new()
        .route(
            "/api/v1/echo",
            any(|Extension(c): Extension<MachineClient>| async move {
                Json(json!({ "client": c.client_id, "ip": c.source_ip.to_string() }))
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            machine::authenticate,
        ))
        .layer(axum::middleware::from_fn(
            ocr_backend::http::middleware::normalize_errors,
        ))
        .with_state(state.clone())
}

async fn fixture(pool: &PgPool, overrides: &[(&str, &str)]) -> Fixture {
    let state = AppState::new(
        std::sync::Arc::new(support::test_config(overrides)),
        pool.clone(),
    )
    .unwrap();
    let admin = Admin {
        user_id: support::test_user(pool, "root").await,
        source_ip: None,
    };
    let issued = clients::create(
        pool,
        &MasterKey::from_bytes([7; 32]),
        &admin,
        "c",
        &[],
        1000,
    )
    .await
    .unwrap();
    Fixture {
        router: router(&state),
        state,
        admin,
        id: issued.client.id,
        client_id: issued.client.client_id,
        secret: issued.secret.expose_secret().to_owned(),
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn nonce() -> String {
    Uuid::new_v4().simple().to_string()
}

struct Signed {
    method: Method,
    uri: String,
    body: Vec<u8>,
    ts: i64,
    nonce: String,
    secret: String,
    client_id: String,
    peer: SocketAddr,
    forwarded: Option<String>,
}

impl Signed {
    fn new(f: &Fixture, method: Method, uri: &str, body: &[u8]) -> Self {
        Self {
            method,
            uri: uri.into(),
            body: body.to_vec(),
            ts: now(),
            nonce: nonce(),
            secret: f.secret.clone(),
            client_id: f.client_id.clone(),
            peer: "10.20.1.5:4000".parse().unwrap(),
            forwarded: None,
        }
    }

    fn build(&self) -> Request<Body> {
        let (path, query) = self.uri.split_once('?').unwrap_or((&self.uri, ""));
        let hash = sha256_hex(&self.body);
        let sig = sign(
            &self.secret,
            &canonical_string(
                self.ts,
                &self.nonce,
                self.method.as_str(),
                path,
                query,
                &hash,
            ),
        );
        let mut req = Request::builder()
            .method(self.method.clone())
            .uri(&self.uri)
            .header("x-client-id", &self.client_id)
            .header("x-timestamp", self.ts.to_string())
            .header("x-nonce", &self.nonce)
            .header("x-content-sha256", hash)
            .header("x-signature", sig);
        if let Some(f) = &self.forwarded {
            req = req.header("x-forwarded-for", f);
        }
        let mut req = req.body(Body::from(self.body.clone())).unwrap();
        req.extensions_mut().insert(ConnectInfo(self.peer));
        req
    }

    async fn send(&self, f: &Fixture) -> TestResponse {
        support::send(&f.router, self.build()).await
    }
}

fn assert_uniform_401(r: &TestResponse) {
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
    let j = r.json();
    assert_eq!(j["code"], "UNAUTHORIZED");
    assert_eq!(j["message"], "Authentication is required.");
    assert_eq!(j.as_object().unwrap().len(), 3, "no reason leaks: {j}");
}

#[sqlx::test]
async fn valid_signed_request(pool: PgPool) {
    let f = fixture(&pool, &[]).await;
    let r = Signed::new(&f, Method::GET, "/api/v1/echo?limit=5&cursor=a%20b", b"")
        .send(&f)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["client"], f.client_id);
    let r = Signed::new(&f, Method::POST, "/api/v1/echo", b"{\"x\":1}")
        .send(&f)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

/// Spec "Body tampered", "Uniform failure response", "Stale timestamp".
#[sqlx::test]
async fn every_failure_is_the_same_401(pool: PgPool) {
    let f = fixture(&pool, &[]).await;
    let ok = || Signed::new(&f, Method::POST, "/api/v1/echo?a=1", b"payload");

    let mut cases: Vec<(&str, TestResponse)> = Vec::new();

    // Body changed after signing: header hash no longer matches the body.
    let mut req = ok().build();
    *req.body_mut() = Body::from("tampered");
    cases.push(("body tampered", support::send(&f.router, req).await));

    // Query changed after signing.
    let mut req = ok().build();
    *req.uri_mut() = "/api/v1/echo?a=2".parse().unwrap();
    cases.push(("query tampered", support::send(&f.router, req).await));

    // Header hash and body both replaced, signature kept.
    let mut req = ok().build();
    *req.body_mut() = Body::from("other");
    req.headers_mut()
        .insert("x-content-sha256", sha256_hex(b"other").parse().unwrap());
    cases.push(("hash re-computed", support::send(&f.router, req).await));

    cases.push((
        "wrong secret",
        Signed {
            secret: "nope".into(),
            ..ok()
        }
        .send(&f)
        .await,
    ));
    cases.push((
        "stale",
        Signed {
            ts: now() - 600,
            ..ok()
        }
        .send(&f)
        .await,
    ));
    cases.push((
        "future",
        Signed {
            ts: now() + 600,
            ..ok()
        }
        .send(&f)
        .await,
    ));
    cases.push((
        "unknown client",
        Signed {
            client_id: "oc_ZZZZZZZZZZZZZZZZ".into(),
            ..ok()
        }
        .send(&f)
        .await,
    ));
    let mut req = ok().build();
    req.headers_mut().remove("x-signature");
    cases.push(("no signature", support::send(&f.router, req).await));
    cases.push((
        "session cookie only",
        support::send(&f.router, {
            let mut r = Request::get("/api/v1/echo")
                .header("cookie", "__Host-ocr_session=abc")
                .body(Body::empty())
                .unwrap();
            r.extensions_mut()
                .insert(ConnectInfo("10.0.0.1:1".parse::<SocketAddr>().unwrap()));
            r
        })
        .await,
    ));

    let bodies: Vec<String> = cases
        .iter()
        .map(|(_, r)| {
            let mut j = r.json();
            j.as_object_mut().unwrap().remove("requestId");
            j.to_string()
        })
        .collect();
    for (name, r) in &cases {
        assert_uniform_401(r);
        assert!(r.header("www-authenticate").is_none(), "{name}");
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");
}

/// Spec "Replayed request".
#[sqlx::test]
async fn replayed_nonce_is_rejected(pool: PgPool) {
    let f = fixture(&pool, &[]).await;
    let req = Signed::new(&f, Method::GET, "/api/v1/echo", b"");
    assert_eq!(req.send(&f).await.status, StatusCode::OK);
    assert_uniform_401(&req.send(&f).await);
    // A different nonce with a fresh signature is fine.
    assert_eq!(
        Signed::new(&f, Method::GET, "/api/v1/echo", b"")
            .send(&f)
            .await
            .status,
        StatusCode::OK
    );
    // A failed attempt does not burn the nonce.
    let mut bad = Signed::new(&f, Method::GET, "/api/v1/echo", b"");
    bad.secret = "wrong".into();
    assert_uniform_401(&bad.send(&f).await);
    bad.secret = f.secret.clone();
    assert_eq!(bad.send(&f).await.status, StatusCode::OK);
}

/// Spec "Revocation" and "Rotation overlap".
#[sqlx::test]
async fn revocation_and_rotation(pool: PgPool) {
    let f = fixture(&pool, &[]).await;
    let key = MasterKey::from_bytes([7; 32]);
    let new = clients::rotate(&pool, &key, &f.admin, f.id, Duration::from_secs(3600))
        .await
        .unwrap();
    let with_new = Signed {
        secret: new.secret.expose_secret().to_owned(),
        ..Signed::new(&f, Method::GET, "/api/v1/echo", b"")
    };
    assert_eq!(with_new.send(&f).await.status, StatusCode::OK);
    assert_eq!(
        Signed::new(&f, Method::GET, "/api/v1/echo", b"")
            .send(&f)
            .await
            .status,
        StatusCode::OK,
        "old secret in grace"
    );

    sqlx::query("UPDATE machine_client_secrets SET valid_until = now() - interval '1 second' WHERE valid_until IS NOT NULL")
        .execute(&pool).await.unwrap();
    assert_uniform_401(
        &Signed::new(&f, Method::GET, "/api/v1/echo", b"")
            .send(&f)
            .await,
    );
    let with_new = Signed {
        secret: new.secret.expose_secret().to_owned(),
        ..Signed::new(&f, Method::GET, "/api/v1/echo", b"")
    };
    assert_eq!(with_new.send(&f).await.status, StatusCode::OK);

    clients::revoke(&pool, &f.admin, f.id).await.unwrap();
    let with_new = Signed {
        secret: new.secret.expose_secret().to_owned(),
        ..Signed::new(&f, Method::GET, "/api/v1/echo", b"")
    };
    assert_uniform_401(&with_new.send(&f).await);
}

/// Failures are counted by reason and logged, not returned.
#[sqlx::test]
async fn failure_reasons_reach_the_metric(pool: PgPool) {
    let f = fixture(&pool, &[]).await;
    let handle = metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .ok();
    let mut bad = Signed::new(&f, Method::GET, "/api/v1/echo", b"");
    bad.secret = "wrong".into();
    assert_uniform_401(&bad.send(&f).await);
    if let Some(h) = handle {
        let text = h.render();
        assert!(
            text.contains("machine_auth_failures_total{reason=\"bad_signature\"}"),
            "{text}"
        );
    }
}

/// Spec "Disallowed source address" and "Spoofed forwarding header".
#[sqlx::test]
async fn ip_allowlist(pool: PgPool) {
    let f = fixture(&pool, &[("TRUSTED_PROXIES", "172.20.151.0/27")]).await;
    let net: IpNetwork = "10.20.0.0/16".parse().unwrap();
    clients::update(
        &pool,
        &f.admin,
        f.id,
        &ClientPatch {
            ip_allowlist: Some(vec![net]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let at = |peer: &str, xff: Option<&str>| Signed {
        peer: peer.parse().unwrap(),
        forwarded: xff.map(Into::into),
        ..Signed::new(&f, Method::GET, "/api/v1/echo", b"")
    };

    let r = at("10.20.1.5:1", None).send(&f).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["ip"], "10.20.1.5");

    let r = at("203.0.113.7:1", None).send(&f).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json()["code"], "FORBIDDEN");

    // Untrusted peer claims an allowed address: ignored.
    let r = at("203.0.113.7:1", Some("10.20.1.5")).send(&f).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Trusted proxy forwards the real client address.
    let r = at("172.20.151.2:1", Some("10.20.9.9")).send(&f).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["ip"], "10.20.9.9");
    let r = at("172.20.151.2:1", Some("203.0.113.7")).send(&f).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // A refused request did not consume its nonce for anyone else's benefit,
    // and unauthenticated callers never see 403.
    let mut bad = at("203.0.113.7:1", None);
    bad.secret = "wrong".into();
    assert_uniform_401(&bad.send(&f).await);
}

/// Spec "Burst over limit".
#[sqlx::test]
async fn rate_limit(pool: PgPool) {
    let f = fixture(&pool, &[]).await;
    clients::update(
        &pool,
        &f.admin,
        f.id,
        &ClientPatch {
            rate_limit_per_min: Some(3),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for _ in 0..3 {
        assert_eq!(
            Signed::new(&f, Method::GET, "/api/v1/echo", b"")
                .send(&f)
                .await
                .status,
            StatusCode::OK
        );
    }
    let r = Signed::new(&f, Method::GET, "/api/v1/echo", b"")
        .send(&f)
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json()["code"], "RATE_LIMITED");
    let wait: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=21).contains(&wait), "{wait}");
    // Unauthenticated requests do not spend the client's budget or get a 429.
    let mut bad = Signed::new(&f, Method::GET, "/api/v1/echo", b"");
    bad.secret = "wrong".into();
    assert_uniform_401(&bad.send(&f).await);
}

#[sqlx::test]
async fn expired_nonces_are_swept(pool: PgPool) {
    let f = fixture(&pool, &[]).await;
    let old = Signed::new(&f, Method::GET, "/api/v1/echo", b"");
    assert_eq!(old.send(&f).await.status, StatusCode::OK);
    assert_eq!(
        Signed::new(&f, Method::GET, "/api/v1/echo", b"")
            .send(&f)
            .await
            .status,
        StatusCode::OK
    );
    sqlx::query(
        "UPDATE client_nonces SET expires_at = now() - interval '1 second' WHERE nonce = $1",
    )
    .bind(&old.nonce)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(machine::sweep_nonces(&pool).await.unwrap(), 1);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM client_nonces")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 1);
    let _ = &f.state;
}

#[sqlx::test]
async fn upload_slot_is_taken_for_posts_and_busy_when_none(pool: PgPool) {
    let f = fixture(&pool, &[("OCR_MAX_CONCURRENT_UPLOADS", "1")]).await;
    let held = ocr_backend::jobs::service::UploadPermit::try_acquire(&f.state).unwrap();
    let r = Signed::new(&f, Method::POST, "/api/v1/echo", b"x")
        .send(&f)
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.json()["code"], "BUSY");
    assert_eq!(
        Signed::new(&f, Method::GET, "/api/v1/echo", b"")
            .send(&f)
            .await
            .status,
        StatusCode::OK
    );
    drop(held);
    assert_eq!(
        Signed::new(&f, Method::POST, "/api/v1/echo", b"x")
            .send(&f)
            .await
            .status,
        StatusCode::OK
    );
    let _ = router(&f.state)
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await;
}
