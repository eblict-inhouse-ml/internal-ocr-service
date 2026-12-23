//! The HTTP side: limits, signature, replay window, durable store, fast ack.

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse as _, Response},
    routing::post,
    Json, Router,
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use secrecy::ExposeSecret as _;
use serde_json::{json, Value};
use sha2::Sha256;

use crate::{
    app::AppState,
    error::{ApiError, ApiResult, ErrorCode},
    jobs::upload::hit_body_limit,
};

pub const PATH: &str = "/webhooks/ocr";

/// Timestamps above this are milliseconds, below it seconds.
const MILLIS_THRESHOLD: i64 = 100_000_000_000;

/// The route, mounted only when webhooks are enabled.
pub fn routes() -> Router<AppState> {
    Router::new().route(PATH, post(receive))
}

fn reject(reason: &'static str, err: ApiError) -> ApiError {
    metrics::counter!("webhook_verification_failures_total", "reason" => reason).increment(1);
    tracing::warn!(reason, "webhook rejected");
    err
}

/// Lowercase hex HMAC-SHA256 of `"<timestamp>:" + raw body`, keyed with the gateway secret.
pub fn sign(secret: &str, timestamp: &str, body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(timestamp.as_bytes());
    mac.update(b":");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn within_tolerance(timestamp: &str, tolerance_secs: i64) -> bool {
    let Ok(ts) = timestamp.trim().parse::<i64>() else {
        return false;
    };
    let secs = if ts > MILLIS_THRESHOLD { ts / 1000 } else { ts };
    (Utc::now().timestamp() - secs).abs() <= tolerance_secs
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

async fn receive(State(state): State<AppState>, req: Request) -> ApiResult<Response> {
    let cfg = &state.config.webhook;
    let (parts, body) = req.into_parts();

    // Cheap structural checks first; nothing is hashed until they pass.
    if !is_json(&parts.headers) {
        return Err(reject(
            "content_type",
            ApiError::new(ErrorCode::UnsupportedMediaType)
                .with_message("Content-Type must be application/json."),
        ));
    }
    let too_large = || reject("too_large", ApiError::new(ErrorCode::PayloadTooLarge));
    let declared =
        header_str(&parts.headers, "content-length").and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > cfg.max_body_bytes) {
        return Err(too_large());
    }
    let raw = axum::body::to_bytes(body, cfg.max_body_bytes)
        .await
        .map_err(|err| {
            if hit_body_limit(&err) {
                too_large()
            } else {
                ApiError::new(ErrorCode::BadRequest)
            }
        })?;

    // Replay window before any event processing, then the signature.
    let unauthorized = |reason| reject(reason, ApiError::new(ErrorCode::Unauthorized));
    let timestamp = header_str(&parts.headers, "x-timestamp")
        .ok_or_else(|| unauthorized("missing_timestamp"))?;
    let signature = header_str(&parts.headers, "x-signature")
        .ok_or_else(|| unauthorized("missing_signature"))?;
    let tolerance = i64::try_from(cfg.tolerance.as_secs()).unwrap_or(i64::MAX);
    if !within_tolerance(timestamp, tolerance) {
        return Err(unauthorized("stale_timestamp"));
    }
    let given = hex::decode(signature.trim()).map_err(|_| unauthorized("bad_signature"))?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(state.config.gateway.api_secret.expose_secret().as_bytes())
            .expect("HMAC accepts any key length");
    mac.update(timestamp.as_bytes());
    mac.update(b":");
    mac.update(&raw);
    mac.verify_slice(&given)
        .map_err(|_| unauthorized("bad_signature"))?;

    // Verified: store durably, then acknowledge. Processing happens later.
    let payload: Value = serde_json::from_slice(&raw)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| {
            ApiError::new(ErrorCode::BadRequest).with_message("The body must be a JSON object.")
        })?;
    let event_id = payload
        .get("eventId")
        .and_then(Value::as_str)
        .or_else(|| header_str(&parts.headers, "x-event-id"))
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.chars().count() <= 200)
        .ok_or_else(|| {
            ApiError::new(ErrorCode::BadRequest).with_message("The event has no eventId.")
        })?
        .to_owned();
    let event_type = ["type", "eventType", "event"]
        .iter()
        .find_map(|k| payload.get(*k).and_then(Value::as_str))
        .map(str::to_owned);
    let occurred_at = payload
        .get("occurredAt")
        .and_then(crate::webhooks::processor::parse_time);

    let inserted = sqlx::query(
        "INSERT INTO webhook_events (event_id, type, occurred_at, payload)
         VALUES ($1, $2, $3, $4) ON CONFLICT (event_id) DO NOTHING",
    )
    .bind(&event_id)
    .bind(event_type.as_deref())
    .bind(occurred_at)
    .bind(&payload)
    .execute(&state.db)
    .await?
    .rows_affected();
    if inserted == 1 {
        state.webhook_wake.notify_one();
    }
    tracing::info!(event_id = %event_id, duplicate = inserted == 0, "webhook accepted");
    Ok((StatusCode::OK, Json(json!({ "status": "ok" }))).into_response())
}
