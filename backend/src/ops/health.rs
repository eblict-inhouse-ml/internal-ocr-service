//! Liveness and readiness. Bodies hold only a status word.

use std::time::Duration;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};

use crate::{app::AppState, error::FinalBody};

const DB_PING_TIMEOUT: Duration = Duration::from_secs(2);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
}

/// Always 200 while the process runs.
async fn healthz() -> Response {
    status_word(StatusCode::OK, "ok")
}

/// 200 when the database answers a ping, 503 otherwise.
async fn readyz(State(state): State<AppState>) -> Response {
    let ping = tokio::time::timeout(DB_PING_TIMEOUT, sqlx::query("SELECT 1").execute(&state.db));
    match ping.await {
        Ok(Ok(_)) => status_word(StatusCode::OK, "ok"),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "readiness: database ping failed");
            status_word(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
        }
        Err(_) => {
            tracing::warn!("readiness: database ping timed out");
            status_word(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
        }
    }
}

fn status_word(status: StatusCode, word: &'static str) -> Response {
    let mut response = (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "status": word })),
    )
        .into_response();
    response.extensions_mut().insert(FinalBody);
    response
}

/// Local liveness/readiness probe for container health checks (the runtime
/// image has no shell or curl): `GET path` on `127.0.0.1:port`, true on a 200.
pub async fn probe(port: u16, path: &str) -> bool {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let attempt = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        let request =
            format!("GET {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut head = [0u8; 32];
        let n = stream.read(&mut head).await.ok()?;
        Some(head[..n].starts_with(b"HTTP/1.1 200") || head[..n].starts_with(b"HTTP/1.0 200"))
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), attempt)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}
