//! Task 7.4: `OCR_MAX_PAGES` (config → validation → 422 `PAGE_LIMIT_EXCEEDED` body).
#![allow(clippy::unwrap_used)]

mod support;

use axum::{
    body::Bytes,
    http::StatusCode,
    response::{IntoResponse as _, Response},
};
use http_body_util::BodyExt as _;
use ocr_backend::{
    error::ApiError,
    jobs::validation::{validate, Document, Limits, MediaType, Rejection},
};
use serde_json::Value;
use support::test_config;

fn fixture(name: &str) -> Bytes {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    Bytes::from(std::fs::read(path).unwrap())
}

fn limits(overrides: &[(&str, &str)]) -> Limits {
    Limits::from(&test_config(overrides).limits)
}

async fn json_of(resp: Response) -> (StatusCode, Value) {
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn rejected(name: &str, overrides: &[(&str, &str)]) -> (StatusCode, Value) {
    let rejection = validate(fixture(name), limits(overrides))
        .await
        .unwrap_err();
    json_of(ApiError::from(rejection).into_response()).await
}

#[tokio::test]
async fn twenty_pages_pass_under_the_default() {
    assert_eq!(limits(&[]).max_pages, 20, "OCR_MAX_PAGES unset → 20");
    let doc = validate(fixture("pdf-20-pages.pdf"), limits(&[]))
        .await
        .unwrap();
    assert_eq!(
        doc,
        Document {
            media_type: MediaType::Pdf,
            pages: 20
        }
    );
}

#[tokio::test]
async fn twenty_one_pages_are_rejected_under_the_default() {
    let (status, json) = rejected("pdf-21-pages.pdf", &[]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json["code"], "PAGE_LIMIT_EXCEEDED");
    assert_eq!(json["details"]["pages"], 21);
    assert_eq!(json["details"]["maxPages"], 20);
    assert_eq!(
        json["message"],
        "The document has 21 pages; the maximum is 20."
    );
}

#[tokio::test]
async fn six_pages_are_rejected_when_the_limit_is_five() {
    let (status, json) = rejected("pdf-6-pages.pdf", &[("OCR_MAX_PAGES", "5")]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json["code"], "PAGE_LIMIT_EXCEEDED");
    assert_eq!(json["details"]["pages"], 6);
    assert_eq!(json["details"]["maxPages"], 5);

    // The same file is fine at the default.
    assert!(validate(fixture("pdf-6-pages.pdf"), limits(&[]))
        .await
        .is_ok());
}

#[tokio::test]
async fn limit_applies_to_tiff_frames_and_images() {
    let tight = [("OCR_MAX_PAGES", "2")];
    assert_eq!(
        validate(fixture("tiff-3-frames.tiff"), limits(&tight)).await,
        Err(Rejection::PageLimit {
            pages: 3,
            max_pages: 2
        })
    );
    let one = [("OCR_MAX_PAGES", "1")];
    for name in ["image.png", "image.jpg", "pdf-1-page.pdf"] {
        assert_eq!(
            validate(fixture(name), limits(&one)).await.unwrap().pages,
            1,
            "{name}"
        );
    }
}
