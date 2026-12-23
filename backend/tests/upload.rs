//! Task 7.2: multipart intake — exactly one `file` part, streaming size cap (413).
//! Change add-handwritten-flag, task 2.1: an optional `isHandWritten` part.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    io,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Multipart, State},
    http::{Request, StatusCode},
    routing::post,
    Json, Router,
};
use futures::StreamExt as _;
use ocr_backend::{
    app::AppState,
    error::ApiResult,
    http::middleware,
    jobs::upload::{read_submission, FALLBACK_FILENAME},
};
use serde_json::{json, Value};
use support::{dead_pool, send, test_config, TestResponse};
use tower_http::limit::RequestBodyLimitLayer;

const BOUNDARY: &str = "ocr-test-boundary-7f3a";
const MIB: usize = 1024 * 1024;

async fn echo(State(state): State<AppState>, multipart: Multipart) -> ApiResult<Json<Value>> {
    let sub = read_submission(multipart, state.config.limits.max_upload_bytes).await?;
    Ok(Json(json!({
        "filename": sub.file.filename,
        "size": sub.file.bytes.len(),
        "handwritten": sub.handwritten,
    })))
}

/// The handler behind the same body limits and error normalization as the API router.
fn app(overrides: &[(&str, &str)]) -> Router {
    let config = Arc::new(test_config(overrides));
    let limit = config.http.body_limit_bytes;
    Router::new()
        .route("/upload", post(echo))
        .layer(DefaultBodyLimit::max(limit))
        .layer(RequestBodyLimitLayer::new(limit))
        .layer(axum::middleware::from_fn(middleware::normalize_errors))
        .layer(axum::middleware::from_fn(middleware::request_context))
        .with_state(AppState::new(config, dead_pool()).unwrap())
}

struct Part<'a> {
    name: &'a str,
    filename: Option<&'a str>,
    data: &'a [u8],
}

fn file(filename: &str, data: &[u8]) -> Vec<u8> {
    body(&[Part {
        name: "file",
        filename: Some(filename),
        data,
    }])
}

fn body(parts: &[Part<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        let disposition = match part.filename {
            Some(f) => format!("form-data; name=\"{}\"; filename=\"{f}\"", part.name),
            None => format!("form-data; name=\"{}\"", part.name),
        };
        out.extend_from_slice(format!("Content-Disposition: {disposition}\r\n").as_bytes());
        out.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        out.extend_from_slice(part.data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    out
}

fn multipart_request(body: impl Into<Body>) -> Request<Body> {
    Request::post("/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(body.into())
        .unwrap()
}

async fn upload(router: &Router, body: Vec<u8>) -> TestResponse {
    send(router, multipart_request(body)).await
}

fn assert_error(resp: &TestResponse, status: StatusCode, code: &str) {
    assert_eq!(resp.status, status, "{}", resp.text());
    let json = resp.json();
    assert_eq!(json["code"], code);
    assert_eq!(json["requestId"].as_str(), resp.header("x-request-id"));
}

#[tokio::test]
async fn single_file_part_is_accepted_with_sanitized_name() {
    let router = app(&[]);
    let resp = upload(
        &router,
        file("../../tmp/scan\u{202E}fdp.pdf", b"%PDF-1.7 body"),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    assert_eq!(
        resp.json(),
        json!({ "filename": "scanfdp.pdf", "size": 13, "handwritten": false })
    );
}

#[tokio::test]
async fn missing_filename_falls_back() {
    let router = app(&[]);
    let resp = upload(
        &router,
        body(&[Part {
            name: "file",
            filename: None,
            data: b"data",
        }]),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    assert_eq!(resp.json()["filename"], FALLBACK_FILENAME);
}

#[tokio::test]
async fn file_at_limit_passes_and_one_byte_over_is_413() {
    let router = app(&[("OCR_MAX_UPLOAD_BYTES", "1024")]);

    let resp = upload(&router, file("a.png", &[7u8; 1024])).await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    assert_eq!(resp.json()["size"], 1024);

    // The whole body (≈1.2 KiB) is under the global layer limit (1 KiB + 64 KiB
    // multipart overhead), so this 413 comes from the per-file cap.
    let resp = upload(&router, file("a.png", &[7u8; 1025])).await;
    assert_error(&resp, StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
    assert_eq!(resp.json()["details"]["maxUploadBytes"], 1024);
}

/// Spec scenario "Oversized upload": a 30 MiB file under the default 25 MiB
/// limit is rejected before the whole body is read.
#[tokio::test]
async fn streamed_30_mib_upload_is_413_without_reading_it_all() {
    static ZEROS: [u8; 64 * 1024] = [0; 64 * 1024];
    let router = app(&[]);

    let head = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.pdf\"\r\n\r\n"
    );
    let tail = format!("\r\n--{BOUNDARY}--\r\n");
    let chunks = 30 * MIB / ZEROS.len();
    let pulled = Arc::new(AtomicUsize::new(0));
    let counter = pulled.clone();
    let stream = futures::stream::iter(
        std::iter::once(Bytes::from(head))
            .chain(std::iter::repeat_n(Bytes::from_static(&ZEROS), chunks))
            .chain(std::iter::once(Bytes::from(tail))),
    )
    .map(move |chunk| {
        counter.fetch_add(chunk.len(), Ordering::SeqCst);
        Ok::<_, io::Error>(chunk)
    });

    // No Content-Length: the request layer cannot reject it up front.
    let resp = send(&router, multipart_request(Body::from_stream(stream))).await;
    assert_error(&resp, StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
    let pulled = pulled.load(Ordering::SeqCst);
    assert!(
        pulled < 26 * MIB,
        "read {pulled} bytes of a 30 MiB body before rejecting it"
    );
}

#[tokio::test]
async fn declared_oversized_length_is_413() {
    let router = app(&[]);
    let mut big = file("big.pdf", &vec![0u8; 30 * MIB]);
    big.shrink_to_fit();
    let len = big.len();
    let req = Request::post("/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header("content-length", len.to_string())
        .body(Body::from(big))
        .unwrap();
    let resp = send(&router, req).await;
    assert_error(&resp, StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
}

#[tokio::test]
async fn extra_parts_are_rejected() {
    let router = app(&[]);
    let cases: [(&str, Vec<u8>); 4] = [
        (
            "extra text field",
            body(&[
                Part {
                    name: "file",
                    filename: Some("a.pdf"),
                    data: b"x",
                },
                Part {
                    name: "email",
                    filename: None,
                    data: b"a@b.c",
                },
            ]),
        ),
        (
            "field before file",
            body(&[
                Part {
                    name: "note",
                    filename: None,
                    data: b"hi",
                },
                Part {
                    name: "file",
                    filename: Some("a.pdf"),
                    data: b"x",
                },
            ]),
        ),
        (
            "two file parts",
            body(&[
                Part {
                    name: "file",
                    filename: Some("a.pdf"),
                    data: b"x",
                },
                Part {
                    name: "file",
                    filename: Some("b.pdf"),
                    data: b"y",
                },
            ]),
        ),
        (
            "wrong part name",
            body(&[Part {
                name: "document",
                filename: Some("a.pdf"),
                data: b"x",
            }]),
        ),
    ];
    for (label, payload) in cases {
        let resp = upload(&router, payload).await;
        assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{label}");
        assert_eq!(resp.json()["code"], "BAD_REQUEST", "{label}");
    }
}

#[tokio::test]
async fn empty_or_non_multipart_bodies_are_400() {
    let router = app(&[]);

    let resp = upload(&router, format!("--{BOUNDARY}--\r\n").into_bytes()).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "BAD_REQUEST");

    let resp = upload(&router, b"not multipart at all".to_vec()).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "BAD_REQUEST");
    assert!(!resp.text().to_lowercase().contains("multer"));

    let req = Request::post("/upload")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let resp = send(&router, req).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "BAD_REQUEST");
}

fn flag(value: &[u8]) -> Part<'_> {
    Part {
        name: "isHandWritten",
        filename: None,
        data: value,
    }
}

fn pdf() -> Part<'static> {
    Part {
        name: "file",
        filename: Some("a.pdf"),
        data: b"%PDF-1.7 body",
    }
}

/// Spec "Handwritten flag on submission": `true`, `false`, absent, either order.
#[tokio::test]
async fn handwritten_flag_is_read_in_either_order() {
    let router = app(&[]);
    let cases: [(&str, Vec<u8>, bool); 4] = [
        ("true after file", body(&[pdf(), flag(b"true")]), true),
        ("false after file", body(&[pdf(), flag(b"false")]), false),
        ("absent", body(&[pdf()]), false),
        ("true before file", body(&[flag(b"true"), pdf()]), true),
    ];
    for (label, payload, expected) in cases {
        let resp = upload(&router, payload).await;
        assert_eq!(resp.status, StatusCode::OK, "{label}: {}", resp.text());
        assert_eq!(resp.json()["handwritten"], expected, "{label}");
        assert_eq!(resp.json()["size"], 13, "{label}");
    }
}

/// Spec "Submission body shape": the flag's misuses are all 400 `BAD_REQUEST`.
#[tokio::test]
async fn bad_handwritten_parts_are_400() {
    let router = app(&[]);
    let long = vec![b't'; 1024];
    let mut cases: Vec<(String, Vec<u8>)> = vec![
        (
            "flag twice".into(),
            body(&[pdf(), flag(b"true"), flag(b"true")]),
        ),
        ("flag without a file".into(), body(&[flag(b"true")])),
        ("1 KiB flag value".into(), body(&[pdf(), flag(&long)])),
    ];
    for value in [
        &b"True"[..],
        b"TRUE",
        b"1",
        b"0",
        b"yes",
        b"",
        b" true",
        b"true ",
        b"false\n",
    ] {
        cases.push((
            format!("value {:?}", String::from_utf8_lossy(value)),
            body(&[pdf(), flag(value)]),
        ));
    }
    for (label, payload) in cases {
        let resp = upload(&router, payload).await;
        assert_error(&resp, StatusCode::BAD_REQUEST, "BAD_REQUEST");
        let message = resp.json()["message"].as_str().unwrap().to_owned();
        assert!(message.contains("isHandWritten"), "{label}: {message}");
    }
}

/// A flag part does not loosen the file size cap.
#[tokio::test]
async fn oversized_file_with_flag_is_still_413() {
    let router = app(&[("OCR_MAX_UPLOAD_BYTES", "1024")]);
    let big = [7u8; 1025];
    let resp = upload(
        &router,
        body(&[
            flag(b"true"),
            Part {
                name: "file",
                filename: Some("a.png"),
                data: &big,
            },
        ]),
    )
    .await;
    assert_error(&resp, StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
}
