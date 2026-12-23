//! Structured JSON logging and header redaction.

use std::fmt;

use axum::http::{header, HeaderMap, HeaderName};
use tracing_subscriber::EnvFilter;

/// Headers whose values never appear in logs, inbound or outbound.
pub const SENSITIVE_HEADERS: [HeaderName; 7] = [
    header::AUTHORIZATION,
    header::PROXY_AUTHORIZATION,
    header::COOKIE,
    header::SET_COOKIE,
    HeaderName::from_static("x-api-key"),
    HeaderName::from_static("x-signature"),
    HeaderName::from_static("x-csrf-token"),
];

const REDACTED: &str = "[REDACTED]";
const MAX_LOGGED_VALUE: usize = 256;

pub fn is_sensitive(name: &HeaderName) -> bool {
    SENSITIVE_HEADERS.contains(name)
}

/// Displays a header map as a JSON object with sensitive values redacted.
pub struct RedactedHeaders<'a>(pub &'a HeaderMap);

impl fmt::Display for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (i, (name, value)) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            let shown: String = if is_sensitive(name) || value.is_sensitive() {
                REDACTED.to_owned()
            } else {
                match value.to_str() {
                    Ok(v) => v.chars().take(MAX_LOGGED_VALUE).collect(),
                    Err(_) => "[binary]".to_owned(),
                }
            };
            let name_json = serde_json::to_string(name.as_str()).map_err(|_| fmt::Error)?;
            let value_json = serde_json::to_string(&shown).map_err(|_| fmt::Error)?;
            write!(f, "{name_json}:{value_json}")?;
        }
        f.write_str("}")
    }
}

/// Installs the global JSON subscriber. `filter` was validated by `Config`.
pub fn init(filter: &str) {
    let filter = EnvFilter::try_new(filter).unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_current_span(true)
        .with_span_list(false)
        .with_target(false)
        .init();
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[test]
    fn sensitive_values_redacted() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_static("sid=abc123"));
        headers.insert("X-API-KEY", HeaderValue::from_static("key-1"));
        headers.insert("X-Signature", HeaderValue::from_static("deadbeef"));
        headers.insert("x-csrf-token", HeaderValue::from_static("csrf-1"));
        headers.insert(header::USER_AGENT, HeaderValue::from_static("curl/8"));
        let out = RedactedHeaders(&headers).to_string();
        for leaked in ["abc123", "key-1", "deadbeef", "csrf-1"] {
            assert!(!out.contains(leaked), "{out}");
        }
        assert!(out.contains("curl/8"));
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["x-api-key"], REDACTED);
    }
}
