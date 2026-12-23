//! Machine-client request signing and verification (design D4, canonical v1).
//!
//! Headers: `X-Client-Id`, `X-Timestamp`, `X-Nonce`, `X-Content-SHA256`,
//! `X-Signature`. The signature is the lowercase hex HMAC-SHA256, keyed with
//! the client secret, of
//!
//! ```text
//! v1\n{timestamp}\n{nonce}\n{METHOD}\n{path}\n{query}\n{sha256(body)}
//! ```
//!
//! `path` is the request path exactly as sent. `query` has its parameters
//! percent-decoded (`+` is a literal plus), sorted by key then value, encoded
//! with the RFC 3986 unreserved set, and joined with `&`; it is empty when
//! there is none. A GET's body hash is the SHA-256 of the empty string.
//!
//! Every authentication failure answers the same 401; the reason goes to the
//! log and to `machine_auth_failures_total{reason}`.

use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};

use axum::{
    body::Body,
    extract::{ConnectInfo, OriginalUri, Request, State},
    http::{HeaderMap, Method},
    middleware::Next,
    response::{IntoResponse as _, Response},
};
use hmac::{Hmac, Mac};
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;

use super::{clients, ip};
use crate::{
    app::AppState,
    error::{ApiError, ErrorCode},
    jobs::{service::UploadPermit, upload::hit_body_limit},
};

type HmacSha256 = Hmac<Sha256>;

pub const EMPTY_BODY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// RFC 3986 unreserved characters stay as they are.
const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// The canonical query: decoded, sorted, re-encoded.
pub fn canonical_query(raw: &str) -> String {
    let mut pairs: Vec<(String, String)> = raw
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let dec = |s: &str| percent_decode_str(s).decode_utf8_lossy().into_owned();
            (dec(k), dec(v))
        })
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                utf8_percent_encode(k, UNRESERVED),
                utf8_percent_encode(v, UNRESERVED)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

pub fn canonical_string(
    timestamp: i64,
    nonce: &str,
    method: &str,
    path: &str,
    raw_query: &str,
    body_sha256: &str,
) -> String {
    format!(
        "v1\n{timestamp}\n{nonce}\n{method}\n{path}\n{}\n{body_sha256}",
        canonical_query(raw_query)
    )
}

/// Lowercase hex HMAC-SHA256 of `canonical` under `secret`.
pub fn sign(secret: &str, canonical: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(canonical.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Constant-time check of a hex signature.
fn signature_matches(secret: &str, canonical: &str, signature_hex: &str) -> bool {
    let Ok(given) = hex::decode(signature_hex) else {
        return false;
    };
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(canonical.as_bytes());
    mac.verify_slice(&given).is_ok()
}

/// Why authentication failed; never shown to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    MalformedHeaders,
    StaleTimestamp,
    UnknownClient,
    ClientInactive,
    BodyHashMismatch,
    BadSignature,
    ReplayedNonce,
}

impl Failure {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MalformedHeaders => "malformed_headers",
            Self::StaleTimestamp => "stale_timestamp",
            Self::UnknownClient => "unknown_client",
            Self::ClientInactive => "client_inactive",
            Self::BodyHashMismatch => "body_hash_mismatch",
            Self::BadSignature => "bad_signature",
            Self::ReplayedNonce => "replayed_nonce",
        }
    }
}

struct Headers {
    client_id: String,
    timestamp: i64,
    nonce: String,
    body_sha256: String,
    signature: String,
}

fn header<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name)?.to_str().ok()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn parse_headers(h: &HeaderMap) -> Option<Headers> {
    let client_id = header(h, "x-client-id")?;
    let nonce = header(h, "x-nonce")?;
    let body_sha256 = header(h, "x-content-sha256")?;
    let signature = header(h, "x-signature")?;
    let timestamp: i64 = header(h, "x-timestamp")?.parse().ok()?;
    let id_ok = client_id.len() == 19
        && client_id.starts_with("oc_")
        && client_id[3..].bytes().all(|b| b.is_ascii_alphanumeric());
    let nonce_ok = (16..=64).contains(&nonce.len())
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    (id_ok && nonce_ok && is_hex64(body_sha256) && is_hex64(signature)).then(|| Headers {
        client_id: client_id.to_owned(),
        timestamp,
        nonce: nonce.to_owned(),
        body_sha256: body_sha256.to_owned(),
        signature: signature.to_owned(),
    })
}

/// The authenticated machine client, in the request extensions.
#[derive(Debug, Clone)]
pub struct MachineClient {
    /// Internal row ID (job ownership).
    pub id: Uuid,
    /// Public `oc_…` ID (audit).
    pub client_id: String,
    pub source_ip: IpAddr,
}

/// An upload slot taken before the body was buffered; the submit handler
/// takes it out of the request extensions.
#[derive(Clone, Default)]
pub struct PermitSlot(Arc<Mutex<Option<UploadPermit>>>);

impl PermitSlot {
    pub fn take(&self) -> Option<UploadPermit> {
        self.0.lock().ok()?.take()
    }
}

fn fail(reason: Failure, client: Option<&str>) -> ApiError {
    metrics::counter!("machine_auth_failures_total", "reason" => reason.as_str()).increment(1);
    tracing::warn!(
        reason = reason.as_str(),
        client = client.unwrap_or("-"),
        "machine authentication failed"
    );
    ApiError::new(ErrorCode::Unauthorized)
}

#[derive(sqlx::FromRow)]
struct ClientRow {
    id: Uuid,
    is_active: bool,
    ip_allowlist: Vec<ipnetwork::IpNetwork>,
    rate_limit_per_min: i32,
}

/// Authenticates `/api/v1` requests (see the module docs for the order) and
/// adds [`MachineClient`] and [`PermitSlot`] to the request.
pub async fn authenticate(State(state): State<AppState>, req: Request, next: Next) -> Response {
    match verify(&state, req).await {
        Ok(req) => next.run(req).await,
        Err(err) => err.into_response(),
    }
}

async fn verify(state: &AppState, req: Request) -> Result<Request, ApiError> {
    let (mut parts, body) = req.into_parts();
    let h = parse_headers(&parts.headers).ok_or_else(|| fail(Failure::MalformedHeaders, None))?;

    // Before the body: cheap checks that need no secret.
    let now = chrono::Utc::now().timestamp();
    let window = i64::try_from(state.config.machine.sig_window.as_secs()).unwrap_or(i64::MAX);
    if (now - h.timestamp).abs() > window {
        return Err(fail(Failure::StaleTimestamp, Some(&h.client_id)));
    }
    let client: ClientRow = sqlx::query_as(
        "SELECT id, is_active, ip_allowlist, rate_limit_per_min FROM machine_clients WHERE client_id = $1",
    )
    .bind(&h.client_id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| fail(Failure::UnknownClient, Some(&h.client_id)))?;
    if !client.is_active {
        return Err(fail(Failure::ClientInactive, Some(&h.client_id)));
    }

    // A request that carries a body takes an upload slot before it is buffered.
    let permit = if parts.method == Method::POST {
        Some(UploadPermit::try_acquire(state)?)
    } else {
        None
    };
    let limit = state.config.http.body_limit_bytes;
    let bytes = axum::body::to_bytes(body, limit).await.map_err(|err| {
        if hit_body_limit(&err) {
            ApiError::new(ErrorCode::PayloadTooLarge)
        } else {
            ApiError::new(ErrorCode::BadRequest).with_message("The request body could not be read.")
        }
    })?;
    let computed: String = sha256_hex(&bytes);
    if !bool::from(computed.as_bytes().ct_eq(h.body_sha256.as_bytes())) {
        return Err(fail(Failure::BodyHashMismatch, Some(&h.client_id)));
    }

    let path = parts
        .extensions
        .get::<OriginalUri>()
        .map_or_else(|| parts.uri.path().to_owned(), |u| u.0.path().to_owned());
    let query = parts.uri.query().unwrap_or("");
    let canonical = canonical_string(
        h.timestamp,
        &h.nonce,
        parts.method.as_str(),
        &path,
        query,
        &computed,
    );
    let secrets: Vec<SecretString> =
        clients::active_secrets(&state.db, &state.config.master_key, client.id).await?;
    if !secrets
        .iter()
        .any(|s| signature_matches(s.expose_secret(), &canonical, &h.signature))
    {
        return Err(fail(Failure::BadSignature, Some(&h.client_id)));
    }

    // Authenticated: from here the caller may learn why it is refused.
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map_or_else(|| IpAddr::from([127, 0, 0, 1]), |c| c.0.ip());
    let source_ip = ip::resolve(peer, &parts.headers, &state.config.trusted_proxies);
    if !ip::allowed(&client.ip_allowlist, source_ip) {
        tracing::warn!(client = %h.client_id, %source_ip, "client address not in its allowlist");
        return Err(ApiError::new(ErrorCode::Forbidden));
    }

    // Replay protection: the nonce is recorded only for a fully valid request.
    let expires = i64::try_from(state.config.machine.sig_window.as_secs() * 2).unwrap_or(i64::MAX);
    let fresh = sqlx::query(
        "INSERT INTO client_nonces (client_fk, nonce, expires_at)
         VALUES ($1, $2, now() + make_interval(secs => $3))
         ON CONFLICT DO NOTHING",
    )
    .bind(client.id)
    .bind(&h.nonce)
    .bind(expires as f64)
    .execute(&state.db)
    .await?
    .rows_affected();
    if fresh == 0 {
        return Err(fail(Failure::ReplayedNonce, Some(&h.client_id)));
    }

    let per_minute = u32::try_from(client.rate_limit_per_min).unwrap_or(1);
    if let Err(retry_after) = state.client_limits.check(client.id, per_minute) {
        return Err(ApiError::new(ErrorCode::RateLimited).with_retry_after(retry_after));
    }

    let slot = PermitSlot::default();
    if let Some(p) = permit {
        if let Ok(mut held) = slot.0.lock() {
            *held = Some(p);
        }
    }
    parts.extensions.insert(slot);
    parts.extensions.insert(MachineClient {
        id: client.id,
        client_id: h.client_id,
        source_ip,
    });
    Ok(Request::from_parts(parts, Body::from(bytes)))
}

/// Deletes expired replay nonces; returns how many.
pub async fn sweep_nonces(db: &sqlx::PgPool) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM client_nonces WHERE expires_at < now()")
            .execute(db)
            .await?
            .rows_affected(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_is_sorted_and_encoded() {
        assert_eq!(canonical_query(""), "");
        assert_eq!(canonical_query("b=2&a=1&a=0"), "a=0&a=1&b=2");
        assert_eq!(canonical_query("q=a%20b&r=a+b&k"), "k=&q=a%20b&r=a%2Bb");
        assert_eq!(canonical_query("x=%7e-._"), "x=~-._");
        assert_eq!(
            canonical_query("cursor=ab%3D%3D&limit=5"),
            "cursor=ab%3D%3D&limit=5"
        );
    }

    #[test]
    fn canonical_string_layout() {
        let c = canonical_string(
            1_704_470_400,
            "nonce-0123456789ab",
            "GET",
            "/api/v1/jobs",
            "limit=5&cursor=x",
            EMPTY_BODY_SHA256,
        );
        assert_eq!(
            c,
            format!("v1\n1704470400\nnonce-0123456789ab\nGET\n/api/v1/jobs\ncursor=x&limit=5\n{EMPTY_BODY_SHA256}")
        );
        assert_eq!(sha256_hex(b""), EMPTY_BODY_SHA256);
    }

    /// The vector published in docs/machine-api.md (task 9.7). Dummy secret.
    #[test]
    fn documented_test_vector() {
        let body = br#"{"hello":"world"}"#;
        let canonical = canonical_string(
            1_704_470_400,
            "AbCdEf0123456789",
            "POST",
            "/api/v1/jobs",
            "format=txt&a=1",
            &sha256_hex(body),
        );
        let signature = sign("dummy-secret-for-docs-only", &canonical);
        assert_eq!(sha256_hex(body), VECTOR_BODY_SHA256);
        assert_eq!(signature, VECTOR_SIGNATURE);
        assert!(signature_matches(
            "dummy-secret-for-docs-only",
            &canonical,
            &signature
        ));
        assert!(!signature_matches("another-secret", &canonical, &signature));
        assert!(!signature_matches(
            "dummy-secret-for-docs-only",
            &canonical,
            "zz"
        ));
    }

    const VECTOR_BODY_SHA256: &str =
        "93a23971a914e5eacbf0a8d25154cda309c3c1c72fbb9914d47c60f3cb681588";
    const VECTOR_SIGNATURE: &str =
        "84fa2236b3bc16f736161e234d7eaaf942b67e5261f62c964a46db2338a120d8";

    #[test]
    fn header_shape() {
        let mut h = HeaderMap::new();
        for (k, v) in [
            ("x-client-id", "oc_ABCDEFGHijklmnop"),
            ("x-timestamp", "1704470400"),
            ("x-nonce", "AbCdEf0123456789"),
            ("x-content-sha256", EMPTY_BODY_SHA256),
            ("x-signature", EMPTY_BODY_SHA256),
        ] {
            h.insert(k, v.parse().unwrap());
        }
        assert!(parse_headers(&h).is_some());
        for (k, bad) in [
            ("x-client-id", "oc_short"),
            ("x-client-id", "xx_ABCDEFGHijklmnop"),
            ("x-timestamp", "yesterday"),
            ("x-nonce", "short"),
            ("x-nonce", "has spaces in it, 16+ chars"),
            ("x-content-sha256", "ABCDEF"),
            ("x-signature", &EMPTY_BODY_SHA256.to_uppercase()),
        ] {
            let mut broken = h.clone();
            broken.insert(k, bad.parse().unwrap());
            assert!(parse_headers(&broken).is_none(), "{k}={bad}");
        }
        let mut missing = h.clone();
        missing.remove("x-nonce");
        assert!(parse_headers(&missing).is_none());
    }
}
