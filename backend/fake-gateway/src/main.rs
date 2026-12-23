//! Standalone fake OCR Gateway for the compose `e2e` profile.
//!
//! Environment: `FAKE_GATEWAY_BIND` (default `0.0.0.0:8080`),
//! `FAKE_GATEWAY_API_KEY`, `FAKE_GATEWAY_API_SECRET`, `FAKE_GATEWAY_BASE_PATH`
//! (default `/dev`), `FAKE_GATEWAY_SIGN_BASE_PATH` (default `false`),
//! `FAKE_GATEWAY_BASIC_AUTH` (`username:password`; unset means no Basic auth),
//! `FAKE_GATEWAY_FORMAT_PARAM` (default `outputFileType`).

use fake_gateway::{standalone_router, FakeGatewayConfig};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let defaults = FakeGatewayConfig::default();
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let config = FakeGatewayConfig {
        api_key: var("FAKE_GATEWAY_API_KEY").unwrap_or(defaults.api_key),
        api_secret: var("FAKE_GATEWAY_API_SECRET").unwrap_or(defaults.api_secret),
        base_path: var("FAKE_GATEWAY_BASE_PATH").unwrap_or(defaults.base_path),
        sign_base_path: var("FAKE_GATEWAY_SIGN_BASE_PATH").is_some_and(|v| v == "true"),
        clock_window_secs: defaults.clock_window_secs,
        basic_auth: var("FAKE_GATEWAY_BASIC_AUTH"),
        format_param: var("FAKE_GATEWAY_FORMAT_PARAM").unwrap_or(defaults.format_param),
    };
    let bind = var("FAKE_GATEWAY_BIND").unwrap_or_else(|| "0.0.0.0:8080".into());
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, base_path = %config.base_path, "fake gateway listening");
    axum::serve(listener, standalone_router(config)).await?;
    Ok(())
}
