//! `ocr-backend check-gateway`: one signed read-only call whose outcome is
//! reported as a single word, so an operator can verify credentials, the IP
//! whitelist, clock skew, and the signed-path setting without seeing a secret.

use std::fmt;

use reqwest::Method;

use super::GatewayClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    Ok,
    /// 401/403: credentials, clock, whitelist, or `OCR_GATEWAY_SIGN_BASE_PATH`.
    Auth,
    Network,
    Tls,
    Http(u16),
}

impl fmt::Display for CheckOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ok => f.write_str("OK"),
            Self::Auth => f.write_str("AUTH"),
            Self::Network => f.write_str("NETWORK"),
            Self::Tls => f.write_str("TLS"),
            Self::Http(code) => write!(f, "HTTP {code}"),
        }
    }
}

/// Fragments of TLS failures in the error chain (rustls and certificate errors).
const TLS_MARKERS: &[&str] = &[
    "tls",
    "certificate",
    "handshake",
    "corrupt message",
    "invalidcontenttype",
    "peer sent",
];

impl GatewayClient {
    /// A single signed `GET /api/notifications/webhooks?page=0&size=1`, no retries.
    pub async fn check(&self) -> CheckOutcome {
        let result = self
            .signed(&self.unary, Method::GET, "/api/notifications/webhooks")
            .query(&[("page", "0"), ("size", "1")])
            .send()
            .await;
        match result {
            Ok(response) => match response.status().as_u16() {
                200..=299 => CheckOutcome::Ok,
                401 | 403 => CheckOutcome::Auth,
                code => CheckOutcome::Http(code),
            },
            Err(err) => {
                let mut chain = String::new();
                let mut source: Option<&dyn std::error::Error> = Some(&err);
                while let Some(s) = source {
                    chain.push_str(&s.to_string().to_lowercase());
                    chain.push('\n');
                    source = s.source();
                }
                if TLS_MARKERS.iter().any(|m| chain.contains(m)) {
                    CheckOutcome::Tls
                } else {
                    CheckOutcome::Network
                }
            }
        }
    }
}
