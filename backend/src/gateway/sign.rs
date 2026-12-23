//! Gateway request signing (ocr-gateway-client spec, "Signed gateway requests").
//!
//! `X-SIGNATURE = lowercase_hex(HMAC-SHA256(secret, "<ts>:<METHOD>:<path>"))`,
//! where `path` excludes the query string and the domain, and is relative to the
//! configured base URL unless `OCR_GATEWAY_SIGN_BASE_PATH` is on.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use url::Url;

/// The exact string that is signed.
pub fn signing_payload(timestamp: i64, method: &str, path: &str) -> String {
    format!("{timestamp}:{method}:{}", strip_query(path))
}

/// Lowercase hex HMAC-SHA256 of the signing payload.
pub fn sign(secret: &[u8], timestamp: i64, method: &str, path: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap_or_else(|_| unreachable!());
    mac.update(signing_payload(timestamp, method, path).as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// The path that is signed for a request to `relative` (e.g. `/api/ocr/upload`)
/// under `base`. With `include_base_path`, the base URL's path prefix (e.g.
/// `/dev`) is prepended.
pub fn signed_path(base: &Url, relative: &str, include_base_path: bool) -> String {
    let relative = strip_query(relative);
    if include_base_path {
        format!("{}{relative}", base.path().trim_end_matches('/'))
    } else {
        relative.to_owned()
    }
}

fn strip_query(path: &str) -> &str {
    path.split_once('?').map_or(path, |(p, _)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected signatures computed independently with Python's hmac module.
    const SECRET: &[u8] = b"test-secret";

    #[test]
    fn documented_vector() {
        assert_eq!(
            signing_payload(1_704_470_400, "POST", "/api/ocr/upload"),
            "1704470400:POST:/api/ocr/upload"
        );
        let sig = sign(SECRET, 1_704_470_400, "POST", "/api/ocr/upload");
        assert_eq!(
            sig,
            "6f36cc32dc7a0cd4d8aa0199694d0f8fd4f41949273636ab4ecb7ab5dcef4207"
        );
        assert_eq!(sig.len(), 64);
        assert!(sig
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }

    #[test]
    fn query_string_excluded() {
        let path = "/api/ocr/download/A6GR70wnjSr3o?format=docx";
        assert_eq!(
            signing_payload(1_704_470_400, "GET", path),
            "1704470400:GET:/api/ocr/download/A6GR70wnjSr3o"
        );
        assert_eq!(
            sign(SECRET, 1_704_470_400, "GET", path),
            "5ee6d53b6d0b755956bf5f6a8168703cfcb0abb3dd04983c22771d597ae34e1f"
        );
    }

    #[test]
    fn base_prefix_modes() {
        let base = Url::parse("https://ocr.bangla.gov.bd/dev").unwrap();
        assert_eq!(
            signed_path(&base, "/api/ocr/upload", false),
            "/api/ocr/upload"
        );
        assert_eq!(
            signed_path(&base, "/api/ocr/upload", true),
            "/dev/api/ocr/upload"
        );
        assert_eq!(
            sign(
                SECRET,
                1_704_470_400,
                "POST",
                &signed_path(&base, "/api/ocr/upload", true)
            ),
            "2934f87930142dd493aa0a796b9249eea29c35d84f559b8781c9066ed5e7750a"
        );
        let root = Url::parse("https://gw.test").unwrap();
        assert_eq!(
            signed_path(&root, "/api/ocr/upload", true),
            "/api/ocr/upload"
        );
    }
}
