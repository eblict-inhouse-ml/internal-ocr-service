//! Shared harness for browser-API tests: an app with fast Argon2, seeded
//! users, and a cookie/CSRF-aware client.
#![allow(dead_code, clippy::unwrap_used)]

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode},
    Router,
};
use fake_gateway::{FakeGateway, FakeGatewayConfig};
use ocr_backend::{app::AppState, auth::session, http};
use secrecy::SecretString;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

use super::TestResponse;

pub const ORIGIN: &str = "https://ocr.test";
pub const PW: &str = "correct horse battery staple";
pub const FAST: [(&str, &str); 3] = [
    ("ARGON2_MEMORY_KIB", "8"),
    ("ARGON2_TIME_COST", "1"),
    ("ARGON2_PARALLELISM", "1"),
];

pub struct App {
    pub state: AppState,
    pub router: Router,
    pub _fake: FakeGateway,
}

pub async fn app(pool: &PgPool, extra: &[(&str, &str)]) -> App {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let mut overrides = FAST.to_vec();
    overrides.extend_from_slice(extra);
    let state = super::gateway_state(pool, &overrides, &fake.base_url(), fake.config());
    App {
        router: http::router(state.clone()),
        state,
        _fake: fake,
    }
}

pub async fn seed(app: &App, name: &str, role: &str) -> Uuid {
    let hash = app
        .state
        .passwords
        .hash(&SecretString::from(PW.to_owned()))
        .unwrap();
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, username, password_hash, role) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(name)
        .bind(hash)
        .bind(role)
        .execute(&app.state.db)
        .await
        .unwrap();
    id
}

#[derive(Clone, Default)]
pub struct Browser {
    pub cookie: Option<String>,
    pub csrf: Option<String>,
}

impl Browser {
    pub fn req(&self, method: Method, uri: &str, body: Option<Value>) -> Request<Body> {
        let mut b = Request::builder().method(method.clone()).uri(uri);
        if let Some(c) = &self.cookie {
            b = b.header("cookie", format!("{}={c}", session::COOKIE_NAME));
        }
        if method != Method::GET {
            b = b.header("origin", ORIGIN);
            if let Some(t) = &self.csrf {
                b = b.header("x-csrf-token", t);
            }
        }
        let body = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = b.body(body).unwrap();
        req.extensions_mut().insert(ConnectInfo(
            "10.20.1.5:4000".parse::<std::net::SocketAddr>().unwrap(),
        ));
        req
    }

    pub async fn send(
        &self,
        app: &App,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> TestResponse {
        super::send(&app.router, self.req(method, uri, body)).await
    }

    pub async fn get(&self, app: &App, uri: &str) -> TestResponse {
        self.send(app, Method::GET, uri, None).await
    }

    pub async fn post(&self, app: &App, uri: &str, body: Value) -> TestResponse {
        self.send(app, Method::POST, uri, Some(body)).await
    }
}

pub fn cookie_of(resp: &TestResponse) -> Option<String> {
    let raw = resp.headers.get_all("set-cookie").iter().find_map(|v| {
        let v = v.to_str().ok()?;
        v.strip_prefix(&format!("{}=", session::COOKIE_NAME))
            .map(str::to_owned)
    })?;
    Some(raw.split(';').next().unwrap().to_owned())
}

pub async fn login_as(app: &App, name: &str, pw: &str) -> TestResponse {
    Browser::default()
        .post(
            app,
            "/api/web/auth/login",
            json!({"username": name, "password": pw}),
        )
        .await
}

pub async fn sign_in(app: &App, name: &str) -> Browser {
    let resp = login_as(app, name, PW).await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let mut b = Browser {
        cookie: cookie_of(&resp),
        csrf: None,
    };
    let s = b.get(app, "/api/web/session").await;
    assert_eq!(s.status, StatusCode::OK, "{}", s.text());
    b.csrf = Some(s.json()["csrfToken"].as_str().unwrap().to_owned());
    b
}

pub fn without_request_id(r: &TestResponse) -> Value {
    let mut j = r.json();
    j.as_object_mut().unwrap().remove("requestId");
    j
}
