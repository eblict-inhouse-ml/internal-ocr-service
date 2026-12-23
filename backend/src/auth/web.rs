//! Extractors for the browser API (`/api/web`): the session, the CSRF check
//! on state-changing methods, and role guards (design D3, D5).

use std::net::{IpAddr, SocketAddr};

use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::{request::Parts, HeaderMap, Method},
};
use subtle::ConstantTimeEq as _;

use super::{
    ip,
    session::{self, Role, SessionUser},
};
use crate::{
    app::AppState,
    error::{ApiError, ErrorCode},
};

pub const CSRF_HEADER: &str = "x-csrf-token";

fn is_unsafe(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// Same-origin check: `Origin` must equal `PUBLIC_ORIGIN`; with no `Origin`,
/// `Sec-Fetch-Site` must be `same-origin`. Anything else, including neither
/// header, is refused.
pub fn check_origin(headers: &HeaderMap, public_origin: &str) -> Result<(), ApiError> {
    let ok = match headers.get("origin").map(|v| v.to_str()) {
        Some(Ok(origin)) => origin == public_origin,
        Some(Err(_)) => false,
        None => headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "same-origin"),
    };
    if ok {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::CsrfFailed))
    }
}

fn check_csrf(
    headers: &HeaderMap,
    session: &SessionUser,
    public_origin: &str,
) -> Result<(), ApiError> {
    let given = headers
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let matches =
        !given.is_empty() && bool::from(given.as_bytes().ct_eq(session.csrf_token.as_bytes()));
    if !matches {
        return Err(ApiError::new(ErrorCode::CsrfFailed));
    }
    check_origin(headers, public_origin)
}

/// An authenticated web session. Rejects with 401 without a valid one, and
/// for POST/PUT/PATCH/DELETE also requires a matching `X-CSRF-Token` and a
/// same-origin request (403 `CSRF_FAILED`). Machine signatures are never consulted.
pub struct WebSession(pub SessionUser);

impl FromRequestParts<AppState> for WebSession {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let token = session::cookie_token(&parts.headers)
            .ok_or_else(|| ApiError::new(ErrorCode::Unauthorized))?;
        let user = session::lookup(&state.db, &state.config.session, token)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::Unauthorized))?;
        if is_unsafe(&parts.method) {
            check_csrf(&parts.headers, &user, &state.config.public_origin)?;
        }
        Ok(Self(user))
    }
}

/// A [`WebSession`] of an `admin`; others get 403 `FORBIDDEN`.
pub struct AdminSession(pub SessionUser);

impl FromRequestParts<AppState> for AdminSession {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let WebSession(user) = WebSession::from_request_parts(parts, state).await?;
        if user.role != Role::Admin {
            return Err(ApiError::new(ErrorCode::Forbidden));
        }
        Ok(Self(user))
    }
}

/// The caller's address, resolved through trusted proxies.
pub struct ClientAddr(pub IpAddr);

impl FromRequestParts<AppState> for ClientAddr {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or_else(|| IpAddr::from([127, 0, 0, 1]), |c| c.0.ip());
        Ok(Self(ip::resolve(
            peer,
            &parts.headers,
            &state.config.trusted_proxies,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    #[test]
    fn origin_rules() {
        let site = "https://ocr.test";
        assert!(check_origin(&headers(&[("origin", site)]), site).is_ok());
        assert!(check_origin(&headers(&[("sec-fetch-site", "same-origin")]), site).is_ok());
        for bad in [
            headers(&[("origin", "https://evil.example")]),
            headers(&[("origin", "https://ocr.test.evil.example")]),
            headers(&[("origin", "http://ocr.test")]),
            headers(&[("origin", "null")]),
            // A present Origin wins over a friendly Sec-Fetch-Site.
            headers(&[
                ("origin", "https://evil.example"),
                ("sec-fetch-site", "same-origin"),
            ]),
            headers(&[("sec-fetch-site", "cross-site")]),
            headers(&[("sec-fetch-site", "same-site")]),
            headers(&[]),
        ] {
            assert_eq!(
                check_origin(&bad, site).unwrap_err().code(),
                ErrorCode::CsrfFailed,
                "{bad:?}"
            );
        }
    }
}
