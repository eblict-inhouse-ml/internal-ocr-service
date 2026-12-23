//! Tasks 6.2–6.8: the gateway client against the fake gateway.
#![allow(clippy::unwrap_used)]

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use fake_gateway::{
    DownloadReply, Endpoint, FakeGateway, FakeGatewayConfig, ProgressReply, SseStep, UploadReply,
};
use futures::StreamExt;
use hmac::{Hmac, Mac};
use ocr_backend::{
    config::GatewayConfig,
    error::ErrorCode,
    gateway::{check::CheckOutcome, GatewayClient, GatewayError, ResultFormat, RetryPolicy},
    ops,
};
use secrecy::SecretString;
use serde_json::json;
use sha2::Sha256;
use tokio::sync::Notify;
use url::Url;

fn client_config(base_url: &str, fake: &FakeGatewayConfig) -> GatewayConfig {
    GatewayConfig {
        base_url: Url::parse(base_url).unwrap(),
        api_key: SecretString::from(fake.api_key.clone()),
        api_secret: SecretString::from(fake.api_secret.clone()),
        basic_auth: fake.basic_auth.clone().map(SecretString::from),
        sign_base_path: fake.sign_base_path,
        upload_file_field: "file".into(),
        download_format_param: "outputFileType".into(),
        layout_algorithm: 1,
        connect_timeout: Duration::from_secs(2),
        request_timeout: Duration::from_secs(5),
        upload_timeout: Duration::from_secs(2),
        sse_idle_timeout: Duration::from_secs(2),
    }
}

fn fast_retries() -> RetryPolicy {
    RetryPolicy {
        attempts: 3,
        base_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(40),
    }
}

fn client_for(cfg: &GatewayConfig) -> GatewayClient {
    GatewayClient::new(cfg)
        .unwrap()
        .with_retry_policy(fast_retries())
}

async fn setup() -> (FakeGateway, GatewayClient) {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let client = client_for(&client_config(&fake.base_url(), fake.config()));
    (fake, client)
}

fn now() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn hand_signature(secret: &str, ts: i64, method: &str, path: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{ts}:{method}:{path}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

// ---- 6.2 fake gateway self-test -------------------------------------------

#[tokio::test]
async fn fake_gateway_accepts_good_and_rejects_bad_signatures() {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let cfg = fake.config().clone();
    let http = reqwest::Client::new();
    // The query is not part of the signed path.
    let url = format!("{}/api/ocr/progress/T1?projectId=1", fake.base_url());
    let send = |ts: i64, sig: String, key: String| {
        http.get(&url)
            .header("X-API-KEY", key)
            .header("X-TIMESTAMP", ts.to_string())
            .header("X-SIGNATURE", sig)
            .send()
    };

    let ts = now();
    let good = hand_signature(&cfg.api_secret, ts, "GET", "/api/ocr/progress/T1");
    assert_eq!(
        send(ts, good.clone(), cfg.api_key.clone())
            .await
            .unwrap()
            .status(),
        200
    );

    let wrong_secret = hand_signature("other", ts, "GET", "/api/ocr/progress/T1");
    assert_eq!(
        send(ts, wrong_secret, cfg.api_key.clone())
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        send(ts, good, "other-key".into()).await.unwrap().status(),
        401
    );

    let stale = ts - 200;
    let stale_sig = hand_signature(&cfg.api_secret, stale, "GET", "/api/ocr/progress/T1");
    assert_eq!(
        send(stale, stale_sig, cfg.api_key.clone())
            .await
            .unwrap()
            .status(),
        401
    );
    let calls = fake.calls();
    assert_eq!(calls.iter().filter(|c| c.authorized).count(), 1);
}

// ---- 6.1 signed path modes end to end -------------------------------------

#[tokio::test]
async fn signed_path_prefix_modes() {
    let fake = FakeGateway::start(FakeGatewayConfig {
        sign_base_path: true,
        ..FakeGatewayConfig::default()
    })
    .await;
    let mut cfg = client_config(&fake.base_url(), fake.config());
    assert!(client_for(&cfg).progress("T1", Some("1")).await.is_ok());
    let path = &fake.calls()[0].path;
    assert_eq!(
        path, "/dev/api/ocr/progress/T1",
        "request goes to base + path"
    );

    cfg.sign_base_path = false;
    let err = client_for(&cfg)
        .progress("T1", Some("1"))
        .await
        .unwrap_err();
    assert!(matches!(err, GatewayError::Auth(401)), "{err:?}");
}

// ---- 18.1 Basic auth at a proxy in front of the gateway -------------------

const PROXY_CREDENTIAL: &str = "proxy-user:proxy:pass";

async fn basic_auth_fake() -> FakeGateway {
    FakeGateway::start(FakeGatewayConfig {
        basic_auth: Some(PROXY_CREDENTIAL.into()),
        ..FakeGatewayConfig::default()
    })
    .await
}

#[tokio::test]
async fn basic_auth_is_sent_with_the_signature_on_every_endpoint() {
    let fake = basic_auth_fake().await;
    let client = client_for(&client_config(&fake.base_url(), fake.config()));
    assert_eq!(client.check().await, CheckOutcome::Ok);
    client.progress("T1", Some("1")).await.unwrap();
    let accepted = client
        .upload(Bytes::from_static(b"png"), "a.png", "image/png")
        .await
        .unwrap();
    client
        .download(
            &accepted.trace_id,
            accepted.project_id.as_deref(),
            ResultFormat::Txt,
        )
        .await
        .unwrap();
    let calls = fake.calls();
    assert_eq!(calls.len(), 4);
    assert!(
        calls.iter().all(|c| c.basic_auth_ok && c.authorized),
        "{calls:?}"
    );
}

#[tokio::test]
async fn missing_or_wrong_basic_auth_reports_auth() {
    let fake = basic_auth_fake().await;
    let mut cfg = client_config(&fake.base_url(), fake.config());
    for credential in [None, Some("proxy-user:wrong-pass")] {
        cfg.basic_auth = credential.map(SecretString::from);
        let client = client_for(&cfg);
        assert_eq!(client.check().await, CheckOutcome::Auth);
        let err = client.progress("T1", Some("1")).await.unwrap_err();
        assert!(matches!(err, GatewayError::Auth(401)), "{err:?}");
        assert_eq!(err.code(), ErrorCode::GatewayAuthFailed);
    }
    assert!(fake.calls().iter().all(|c| !c.basic_auth_ok));
}

#[tokio::test]
async fn no_authorization_header_without_basic_auth() {
    let (fake, client) = setup().await;
    client.progress("T1", Some("1")).await.unwrap();
    assert!(!fake.calls()[0].sent_authorization);
}

// ---- 6.3 unary client ------------------------------------------------------

#[tokio::test]
async fn retries_503_then_succeeds() {
    let (fake, client) = setup().await;
    fake.script(|s| s.fail_next(Endpoint::Progress, [503, 503]));
    client.progress("T1", Some("1")).await.unwrap();
    assert_eq!(fake.calls_to(Endpoint::Progress), 3);
    assert!(fake.calls().iter().all(|c| c.authorized));
}

#[tokio::test]
async fn retry_carries_new_timestamp_and_signature() {
    let (fake, client) = setup().await;
    fake.script(|s| {
        s.fail_next(Endpoint::Progress, [503]);
        // The failure arrives after >1 s, so the retry lands in a later second.
        s.fail_delay = Some(Duration::from_millis(1100));
    });
    client.progress("T1", Some("1")).await.unwrap();
    let calls = fake.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|c| c.authorized));
    assert_ne!(calls[0].timestamp, calls[1].timestamp);
    assert_ne!(calls[0].signature, calls[1].signature);
}

#[tokio::test]
async fn retries_exhausted_is_unavailable() {
    let (fake, client) = setup().await;
    fake.script(|s| s.fail_next(Endpoint::Progress, [503, 502, 429]));
    let err = client.progress("T1", Some("1")).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::GatewayUnavailable);
    assert_eq!(fake.calls_to(Endpoint::Progress), 3);
}

#[tokio::test]
async fn auth_failure_is_not_retried() {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let mut cfg = client_config(&fake.base_url(), fake.config());
    cfg.api_secret = SecretString::from("wrong-secret".to_owned());
    let err = client_for(&cfg)
        .progress("T1", Some("1"))
        .await
        .unwrap_err();
    assert!(matches!(err, GatewayError::Auth(401)));
    assert_eq!(err.code(), ErrorCode::GatewayAuthFailed);
    assert_eq!(fake.calls_to(Endpoint::Progress), 1);

    fake.script(|s| s.fail_next(Endpoint::Progress, [403]));
    let ok_client = client_for(&client_config(&fake.base_url(), fake.config()));
    let err = ok_client.progress("T1", Some("1")).await.unwrap_err();
    assert!(matches!(err, GatewayError::Auth(403)));
    assert_eq!(fake.calls_to(Endpoint::Progress), 2);
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let (fake, client) = setup().await;
    fake.script(|s| s.fail_next(Endpoint::Progress, [302]));
    let err = client.progress("T1", Some("1")).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::GatewayBadResponse);
    assert!(fake.calls().iter().all(|c| !c.path.contains("redirected")));
    assert_eq!(fake.calls().len(), 1);
}

// ---- 6.4 upload -------------------------------------------------------------

#[tokio::test]
async fn upload_success_sends_one_file_part() {
    let (fake, client) = setup().await;
    fake.script(|s| {
        s.upload.push_back(UploadReply::Accept {
            project_id: 1,
            trace_id: "A6GR70wnjSr3o".into(),
        });
    });
    let accepted = client
        .upload(
            Bytes::from_static(b"%PDF-1.7 fake"),
            "scan.pdf",
            "application/pdf",
        )
        .await
        .unwrap();
    assert_eq!(accepted.trace_id, "A6GR70wnjSr3o");
    assert_eq!(accepted.project_id.as_deref(), Some("1"));
    let call = &fake.calls()[0];
    assert_eq!(
        call.upload_fields,
        ["file"],
        "one file part and no email field"
    );
    assert_eq!(call.upload_bytes, 13);
}

#[tokio::test]
async fn upload_field_name_is_configurable() {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let mut cfg = client_config(&fake.base_url(), fake.config());
    cfg.upload_file_field = "document".into();
    client_for(&cfg)
        .upload(Bytes::from_static(b"x"), "a.png", "image/png")
        .await
        .unwrap();
    assert_eq!(fake.calls()[0].upload_fields, ["document"]);
}

#[tokio::test]
async fn upload_without_trace_id_is_bad_response() {
    let (fake, client) = setup().await;
    fake.script(|s| s.upload.push_back(UploadReply::MissingTraceId));
    let err = client
        .upload(Bytes::from_static(b"x"), "a.png", "image/png")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::GatewayBadResponse);
}

#[tokio::test]
async fn upload_timeout_after_send_is_uncertain_and_not_retried() {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    fake.script(|s| {
        s.upload.push_back(UploadReply::Delay(
            Duration::from_secs(3),
            Box::new(UploadReply::Accept {
                project_id: 1,
                trace_id: "LATE".into(),
            }),
        ));
    });
    let mut cfg = client_config(&fake.base_url(), fake.config());
    cfg.upload_timeout = Duration::from_millis(500);
    let err = client_for(&cfg)
        .upload(Bytes::from_static(b"x"), "a.png", "image/png")
        .await
        .unwrap_err();
    assert!(matches!(err, GatewayError::UploadUncertain(_)), "{err:?}");
    assert_eq!(err.code(), ErrorCode::GatewayUploadUncertain);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.calls_to(Endpoint::Upload), 1);
}

#[tokio::test]
async fn upload_connection_refused_is_unavailable() {
    let fake_cfg = FakeGatewayConfig::default();
    let cfg = client_config("http://127.0.0.1:1/dev", &fake_cfg);
    let err = client_for(&cfg)
        .upload(Bytes::from_static(b"x"), "a.png", "image/png")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::GatewayUnavailable);
}

#[tokio::test]
async fn upload_auth_failure_is_reported_once() {
    let (fake, client) = setup().await;
    fake.script(|s| s.upload.push_back(UploadReply::Status(401)));
    let err = client
        .upload(Bytes::from_static(b"x"), "a.png", "image/png")
        .await
        .unwrap_err();
    assert!(matches!(err, GatewayError::Auth(401)));
    assert_eq!(fake.calls_to(Endpoint::Upload), 1);
}

// ---- 6.5 SSE and progress --------------------------------------------------

async fn collect_statuses(client: &GatewayClient, trace: &str) -> Vec<Result<String, String>> {
    let mut stream = client.status_stream(trace, Some("1"), false).await.unwrap();
    let mut out = Vec::new();
    while let Some(item) = stream.next_status().await {
        let failed = item.is_err();
        out.push(item.map_err(|e| format!("{e:?}")));
        if failed {
            break;
        }
    }
    out
}

#[tokio::test]
async fn sse_success_path() {
    let (_fake, client) = setup().await;
    let statuses = collect_statuses(&client, "T1").await;
    assert_eq!(
        statuses,
        [
            Ok("OCR_PROCESSING".to_owned()),
            Ok("OCR_SUCCESS".to_owned())
        ]
    );
}

#[tokio::test]
async fn sse_queued_path_json_events() {
    let (fake, client) = setup().await;
    fake.script(|s| {
        s.sse.insert(
            "T2".into(),
            vec![
                SseStep::JsonStatus("PDF_PROCESSING".into()),
                SseStep::JsonStatus("QUEUED".into()),
            ],
        );
    });
    let statuses = collect_statuses(&client, "T2").await;
    assert_eq!(
        statuses,
        [Ok("PDF_PROCESSING".to_owned()), Ok("QUEUED".to_owned())]
    );
}

#[tokio::test]
async fn sse_early_drop_ends_without_terminal() {
    let (fake, client) = setup().await;
    fake.script(|s| {
        s.sse
            .insert("T3".into(), vec![SseStep::Status("OCR_PROCESSING".into())]);
    });
    let statuses = collect_statuses(&client, "T3").await;
    assert_eq!(statuses, [Ok("OCR_PROCESSING".to_owned())]);
}

#[tokio::test]
async fn sse_idle_timeout() {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    fake.script(|s| {
        s.sse.insert(
            "T4".into(),
            vec![
                SseStep::Status("OCR_PROCESSING".into()),
                SseStep::Wait(Duration::from_secs(5)),
                SseStep::Status("OCR_SUCCESS".into()),
            ],
        );
    });
    let mut cfg = client_config(&fake.base_url(), fake.config());
    cfg.sse_idle_timeout = Duration::from_millis(500);
    let statuses = collect_statuses(&client_for(&cfg), "T4").await;
    assert_eq!(statuses[0], Ok("OCR_PROCESSING".to_owned()));
    assert!(statuses[1].as_ref().unwrap_err().contains("StreamIdle"));
}

#[tokio::test]
async fn progress_fields_parsed() {
    let (fake, client) = setup().await;
    fake.script(|s| {
        s.progress
            .entry("T5".into())
            .or_default()
            .push_back(ProgressReply::Json(json!({
                "status": "OCR_QUEUED", "estimatedTime": 120,
                "totalPages": 12, "processedPages": 5, "queuedPages": 7, "processingPages": 0
            })));
    });
    let p = client.progress("T5", Some("1")).await.unwrap();
    assert_eq!(p.status.as_deref(), Some("OCR_QUEUED"));
    assert_eq!((p.processed_pages, p.total_pages), (Some(5), Some(12)));
    assert_eq!((p.queued_pages, p.processing_pages), (Some(7), Some(0)));
    assert_eq!(p.estimated_time, Some(json!(120)));
}

// ---- 6.6 download and delivery listing --------------------------------------

#[tokio::test]
async fn download_streams_without_buffering_the_body() {
    let (fake, client) = setup().await;
    let gate = Arc::new(Notify::new());
    fake.script(|s| {
        s.download.insert(
            ("T6".into(), "txt".into()),
            DownloadReply::Gated {
                first: Bytes::from("প্রথম অংশ "),
                rest: Bytes::from("বাকি অংশ"),
                gate: gate.clone(),
            },
        );
    });
    let mut body = client
        .download("T6", Some("1"), ResultFormat::Txt)
        .await
        .unwrap();
    // The first chunk arrives while the fake still withholds the rest: the
    // client hands bytes on as they come instead of buffering the full body.
    let first = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .expect("first chunk before the body completes")
        .unwrap()
        .unwrap();
    assert_eq!(first, Bytes::from("প্রথম অংশ "));
    gate.notify_one();
    let mut rest = Vec::new();
    while let Some(chunk) = body.next().await {
        rest.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(rest, "বাকি অংশ".as_bytes());
}

#[tokio::test]
async fn download_second_format_makes_no_upload() {
    let (fake, client) = setup().await;
    fake.script(|s| {
        s.download.insert(
            ("T7".into(), "txt".into()),
            DownloadReply::Body("text".into()),
        );
        s.download.insert(
            ("T7".into(), "docx".into()),
            DownloadReply::Body("PK docx".into()),
        );
    });
    for (format, expected) in [(ResultFormat::Txt, "text"), (ResultFormat::Docx, "PK docx")] {
        let mut body = client.download("T7", Some("1"), format).await.unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(bytes, expected.as_bytes());
    }
    assert_eq!(fake.calls_to(Endpoint::Download), 2);
    assert_eq!(fake.calls_to(Endpoint::Upload), 0);
    assert_eq!(fake.calls_to(Endpoint::SseStatus), 0);
    let queries: Vec<_> = fake.calls().into_iter().map(|c| c.query).collect();
    assert_eq!(
        queries,
        [
            Some("projectId=1&outputFileType=txt&layoutAlgorithm=1".into()),
            Some("projectId=1&outputFileType=docx&layoutAlgorithm=1".into())
        ]
    );
}

#[tokio::test]
async fn download_format_param_is_configurable_and_gone_maps() {
    let fake = FakeGateway::start(FakeGatewayConfig {
        format_param: "type".into(),
        ..FakeGatewayConfig::default()
    })
    .await;
    let mut cfg = client_config(&fake.base_url(), fake.config());
    cfg.download_format_param = "type".into();
    let client = client_for(&cfg);
    client
        .download("T8", Some("1"), ResultFormat::Docx)
        .await
        .unwrap();
    assert_eq!(
        fake.calls()[0].query.as_deref(),
        Some("projectId=1&type=docx&layoutAlgorithm=1")
    );

    fake.script(|s| {
        s.download
            .insert(("T9".into(), "docx".into()), DownloadReply::Status(410));
        s.download
            .insert(("T10".into(), "docx".into()), DownloadReply::Status(404));
    });
    for trace in ["T9", "T10"] {
        let err = client
            .download(trace, Some("1"), ResultFormat::Docx)
            .await
            .err()
            .unwrap();
        assert_eq!(err.code(), ErrorCode::ResultUnavailable);
    }
}

/// OCR API doc V3.0: `projectId` is required on SSE status, progress and
/// download; download also needs `outputFileType` and `layoutAlgorithm`. The
/// query is never signed, so every call still passes the fake's signature check.
#[tokio::test]
async fn doc_v3_query_parameters_are_sent_and_unsigned() {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let mut cfg = client_config(&fake.base_url(), fake.config());
    cfg.layout_algorithm = 2;
    let client = client_for(&cfg);

    let mut stream = client
        .status_stream("T20", Some("77"), false)
        .await
        .unwrap();
    while stream.next_status().await.is_some() {}
    client.progress("T20", Some("77")).await.unwrap();
    client
        .download("T20", Some("77"), ResultFormat::Docx)
        .await
        .unwrap();

    let calls: Vec<_> = fake
        .calls()
        .into_iter()
        .map(|c| (c.endpoint.unwrap(), c.query, c.authorized))
        .collect();
    assert_eq!(
        calls,
        [
            (Endpoint::SseStatus, Some("projectId=77".into()), true),
            (Endpoint::Progress, Some("projectId=77".into()), true),
            (
                Endpoint::Download,
                Some("projectId=77&outputFileType=docx&layoutAlgorithm=2".into()),
                true
            ),
        ]
    );
}

/// Without a project id (an upload response that lacked one) the parameter
/// is left out; a gateway that requires it answers 400, a non-retried error.
#[tokio::test]
async fn missing_project_id_is_left_out_and_rejected_by_the_gateway() {
    let (fake, client) = setup().await;
    let err = client.progress("T21", None).await.unwrap_err();
    assert!(matches!(err, GatewayError::BadResponse(_)), "{err:?}");
    let err = client
        .download("T21", None, ResultFormat::Txt)
        .await
        .err()
        .unwrap();
    assert!(matches!(err, GatewayError::BadResponse(_)), "{err:?}");
    let queries: Vec<_> = fake.calls().into_iter().map(|c| c.query).collect();
    assert_eq!(
        queries,
        [None, Some("outputFileType=txt&layoutAlgorithm=1".into())]
    );
}

#[tokio::test]
async fn webhook_delivery_listing_parses_with_unsigned_query() {
    let (fake, client) = setup().await;
    fake.script(|s| {
        s.deliveries = Some(json!({"content": [
            {"eventId": "evt-1", "status": "EXHAUSTED", "attemptCount": 6,
             "lastResponseStatus": 500, "lastError": "connect timeout"},
            {"eventId": "evt-2", "status": "DELIVERED", "attemptCount": 1}
        ]}));
    });
    let list = client.webhook_deliveries(0, 20).await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].status, "EXHAUSTED");
    assert_eq!(list[0].last_error.as_deref(), Some("connect timeout"));
    let call = &fake.calls()[0];
    assert!(call.authorized, "the signature covers the path only");
    assert_eq!(call.query.as_deref(), Some("page=0&size=20"));
}

// ---- 6.7 check-gateway -------------------------------------------------------

#[tokio::test]
async fn check_outcomes() {
    let (fake, client) = setup().await;
    assert_eq!(client.check().await, CheckOutcome::Ok);

    fake.script(|s| s.fail_next(Endpoint::WebhookDeliveries, [500]));
    assert_eq!(client.check().await, CheckOutcome::Http(500));
    assert_eq!(client.check().await.to_string(), "OK");

    let mut cfg = client_config(&fake.base_url(), fake.config());
    cfg.api_secret = SecretString::from("wrong".to_owned());
    assert_eq!(client_for(&cfg).check().await, CheckOutcome::Auth);

    let closed = client_config("http://127.0.0.1:1/dev", fake.config());
    assert_eq!(client_for(&closed).check().await, CheckOutcome::Network);
    assert_eq!(CheckOutcome::Http(503).to_string(), "HTTP 503");
}

// ---- 6.8 metrics ------------------------------------------------------------

#[tokio::test]
async fn gateway_metrics_exported() {
    let handle = ops::metrics::install();
    let (fake, client) = setup().await;
    client.progress("T1", Some("1")).await.unwrap();
    fake.script(|s| s.fail_next(Endpoint::Progress, [401]));
    let _ = client.progress("T1", Some("1")).await;

    let text = handle.render();
    assert!(text.contains("gateway_requests_total"), "{text}");
    assert!(text.contains(r#"endpoint="progress""#));
    assert!(text.contains(r#"outcome="ok""#));
    assert!(text.contains(r#"outcome="auth_failed""#));
    assert!(text.contains("gateway_request_duration_seconds"));
    assert!(text.contains("gateway_auth_failures_total"));
    assert!(!text.contains(&fake.config().api_key));
}

/// Change add-handwritten-flag, spec "Handwritten flag on the status stream":
/// `isHandWritten=true` rides only on the SSE status call, only for a
/// handwritten job, and stays outside the signature like any query.
#[tokio::test]
async fn handwritten_flag_is_sent_only_on_sse_status_when_true() {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let client = client_for(&client_config(&fake.base_url(), fake.config()));

    for (trace, project, handwritten) in [("T30", Some("1"), true), ("T31", Some("1"), false)] {
        let mut stream = client
            .status_stream(trace, project, handwritten)
            .await
            .unwrap();
        while stream.next_status().await.is_some() {}
    }
    // The fake insists on `projectId` (doc V3.0) and answers 400 without it;
    // only the request's query matters here.
    let no_project = client.status_stream("T32", None, true).await;
    assert!(matches!(no_project, Err(GatewayError::BadResponse(_))));
    client.progress("T30", Some("1")).await.unwrap();
    client
        .download("T30", Some("1"), ResultFormat::Txt)
        .await
        .unwrap();

    let calls = fake.calls();
    let sse: Vec<_> = calls
        .iter()
        .filter(|c| c.endpoint == Some(Endpoint::SseStatus))
        .map(|c| (c.query.clone(), c.authorized))
        .collect();
    assert_eq!(
        sse,
        [
            (Some("projectId=1&isHandWritten=true".into()), true),
            (Some("projectId=1".into()), true),
            (Some("isHandWritten=true".into()), true),
        ]
    );
    for call in calls
        .iter()
        .filter(|c| c.endpoint != Some(Endpoint::SseStatus))
    {
        let query = call.query.as_deref().unwrap_or_default();
        assert!(
            !query.contains("isHandWritten"),
            "{:?}: {query}",
            call.endpoint
        );
        assert!(call.authorized);
    }
}
