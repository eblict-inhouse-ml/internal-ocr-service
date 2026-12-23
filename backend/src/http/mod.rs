//! HTTP surface: router assembly and the hardening layers (design D3, service-operations spec).

pub mod middleware;
pub mod request_id;
pub mod v1;
pub mod web;

use axum::{error_handling::HandleErrorLayer, extract::DefaultBodyLimit, http::StatusCode, Router};
use tower::{limit::GlobalConcurrencyLimitLayer, ServiceBuilder};
use tower_http::{
    limit::RequestBodyLimitLayer, sensitive_headers::SetSensitiveHeadersLayer,
    timeout::TimeoutLayer,
};

use crate::{app::AppState, ops, telemetry::SENSITIVE_HEADERS, webhooks};

/// Builds the public API router.
///
/// Layers, outermost first: request context (ID, span, log, metrics) →
/// uniform error bodies → sensitive-header marking → concurrency cap with load
/// shedding → body limit. Non-streaming routes also get the request timeout;
/// SSE routes (added in later sections) are merged outside it.
pub fn router(state: AppState) -> Router {
    let http = state.config.http.clone();

    let mut timed = Router::new()
        .merge(ops::health::routes())
        .merge(v1::routes(&state))
        .merge(web::routes());
    // Webhooks are opt-in: when off, the route does not exist and the router's 404 applies.
    if state.config.webhook.enabled {
        timed = timed.merge(webhooks::receiver::routes());
    }
    let timed = timed.layer(TimeoutLayer::with_status_code(
        StatusCode::REQUEST_TIMEOUT,
        http.request_timeout,
    ));

    let routes = Router::new()
        .merge(timed)
        .merge(v1::streaming_routes(&state))
        .merge(web::streaming_routes());
    // Served under a path prefix (e.g. behind a shared gateway at /intOCR): nothing
    // answers outside it, and `OriginalUri` keeps the prefix, so machine signatures
    // cover the path exactly as the client sent it.
    let base = state.config.base_path.clone();
    let routes = if base.is_empty() {
        routes
    } else {
        Router::new().nest(&base, routes)
    };
    routes
        .fallback(middleware::not_found)
        .layer(DefaultBodyLimit::max(http.body_limit_bytes))
        .layer(RequestBodyLimitLayer::new(http.body_limit_bytes))
        .layer(
            ServiceBuilder::new()
                .layer(HandleErrorLayer::new(middleware::overloaded))
                .load_shed()
                .layer(GlobalConcurrencyLimitLayer::new(
                    http.max_concurrent_requests,
                )),
        )
        .layer(SetSensitiveHeadersLayer::new(SENSITIVE_HEADERS))
        .layer(axum::middleware::from_fn(middleware::normalize_errors))
        .layer(axum::middleware::from_fn(middleware::request_context))
        .with_state(state)
}
