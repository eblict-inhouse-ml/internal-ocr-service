//! Task 9.7: docs/machine-api.md stays true. The test vector matches the
//! implementation, and the Python, Node.js, and curl examples — extracted from
//! the document itself — complete a real submit → poll → download against a
//! listening server and the fake gateway.
#![allow(clippy::unwrap_used)]

mod support;

use std::{net::SocketAddr, process::Command, time::Duration};

use fake_gateway::{Endpoint, FakeGateway, FakeGatewayConfig};
use ocr_backend::{
    auth::{
        clients::{self, Admin},
        machine::{canonical_string, sha256_hex, sign},
    },
    config::MasterKey,
    http,
    jobs::tracker::{Tracker, TrackerSettings},
};
use secrecy::ExposeSecret as _;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

fn doc() -> String {
    std::fs::read_to_string(format!(
        "{}/../docs/machine-api.md",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// The first fenced code block tagged `lang`.
fn code_block(doc: &str, lang: &str) -> String {
    let start = doc
        .find(&format!("```{lang}\n"))
        .unwrap_or_else(|| panic!("no {lang} block"))
        + lang.len()
        + 4;
    let end = start + doc[start..].find("\n```").unwrap();
    doc[start..end].to_owned()
}

#[test]
fn documented_test_vector_matches_the_implementation() {
    let doc = doc();
    let body = br#"{"hello":"world"}"#;
    assert_eq!(body.len(), 17);
    let hash = sha256_hex(body);
    let canonical = canonical_string(
        1_704_470_400,
        "AbCdEf0123456789",
        "POST",
        "/api/v1/jobs",
        "format=txt&a=1",
        &hash,
    );
    let signature = sign("dummy-secret-for-docs-only", &canonical);
    for value in [
        hash.as_str(),
        signature.as_str(),
        "dummy-secret-for-docs-only",
        "1704470400",
        "AbCdEf0123456789",
        "a=1&format=txt",
    ] {
        assert!(
            doc.contains(&format!("`{value}`")),
            "{value} missing from docs/machine-api.md"
        );
    }
}

async fn run_examples(pool: PgPool, base_path: &str) {
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let state = support::gateway_state(
        &pool,
        &[("OCR_BASE_PATH", base_path)],
        &fake.base_url(),
        fake.config(),
    );
    let admin = Admin {
        user_id: support::test_user(&pool, "root").await,
        source_ip: None,
    };
    let issued = clients::create(
        &pool,
        &MasterKey::from_bytes([7; 32]),
        &admin,
        "docs",
        &[],
        600,
    )
    .await
    .unwrap();

    let shutdown = CancellationToken::new();
    let settings = TrackerSettings {
        sweep_every: Duration::from_millis(100),
        poll_interval: Duration::from_millis(100),
        ..TrackerSettings::from_config(&state.config)
    };
    let tracker = Tracker::new(state.clone(), settings).spawn(shutdown.clone());
    ocr_backend::jobs::fanout::start_listener(
        pool.clone(),
        state.job_updates.clone(),
        shutdown.clone(),
    )
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = http::router(state).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let doc = doc();
    let dir = tempfile::tempdir().unwrap();
    let png = format!("{}/tests/fixtures/image.png", env!("CARGO_MANIFEST_DIR"));
    let examples = [
        ("python", "py", "python3", vec!["-I"]),
        ("javascript", "js", "node", vec![]),
        ("bash", "sh", "bash", vec![]),
    ];
    // Each example runs as printed text, then with `OCR_HANDWRITTEN=true`
    // (change add-handwritten-flag, task 5.1).
    let runs = examples
        .iter()
        .flat_map(|e| [(e.clone(), None), (e.clone(), Some("true"))]);
    for ((lang, ext, program, flags), handwritten) in runs {
        let script = dir.path().join(format!("example.{ext}"));
        std::fs::write(&script, code_block(&doc, lang)).unwrap();
        let (program, flags, script) = (program.to_owned(), flags.clone(), script.clone());
        let (cid, secret, png) = (
            issued.client.client_id.clone(),
            issued.secret.expose_secret().to_owned(),
            png.clone(),
        );
        let base_url = format!("http://{addr}{base_path}");
        let out = tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new(&program);
            cmd.args(&flags)
                .arg(&script)
                .env("OCR_BASE_URL", base_url)
                .env("OCR_CLIENT_ID", cid)
                .env("OCR_CLIENT_SECRET", secret)
                .env("OCR_FILE", png)
                .env_remove("OCR_HANDWRITTEN");
            if let Some(value) = handwritten {
                cmd.env("OCR_HANDWRITTEN", value);
            }
            cmd.output().unwrap()
        })
        .await
        .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "{lang} example ({handwritten:?}) failed:\n{stdout}\n{stderr}"
        );
        assert!(
            stdout.contains("RESULT: OCR result for TRACE"),
            "{lang} ({handwritten:?}): {stdout}"
        );
    }

    // Three runs sent the flag; each of their status-stream calls carried it,
    // and no other run's did.
    let flagged: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE handwritten")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(flagged, 3, "one handwritten job per example");
    let sse_flags: Vec<bool> = fake
        .calls()
        .iter()
        .filter(|c| c.endpoint == Some(Endpoint::SseStatus))
        .map(|c| {
            c.query
                .as_deref()
                .unwrap_or_default()
                .split('&')
                .any(|kv| kv == "isHandWritten=true")
        })
        .collect();
    assert_eq!(sse_flags.len(), 6, "{sse_flags:?}");
    assert_eq!(sse_flags.iter().filter(|f| **f).count(), 3, "{sse_flags:?}");

    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE status = 'completed'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(jobs, 6, "each example ran one job to completion, twice");
    shutdown.cancel();
    tracker.await.unwrap();
}

#[sqlx::test]
async fn python_node_and_curl_examples_work(pool: PgPool) {
    run_examples(pool, "").await;
}

/// Behind the shared gateway the service lives under a prefix that must be signed.
#[sqlx::test]
async fn examples_work_under_a_path_prefix(pool: PgPool) {
    run_examples(pool, "/intOCR").await;
}

/// Task 12.5: the webhook runbook names the real flag, route, limits, and headers.
#[test]
fn operations_guide_matches_the_webhook_implementation() {
    let ops = std::fs::read_to_string(format!(
        "{}/../docs/operations.md",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let env_example =
        std::fs::read_to_string(format!("{}/../.env.example", env!("CARGO_MANIFEST_DIR"))).unwrap();
    assert!(ops.contains(ocr_backend::webhooks::receiver::PATH), "route");
    for var in [
        "OCR_WEBHOOK_ENABLED",
        "OCR_WEBHOOK_MAX_BODY_BYTES",
        "OCR_WEBHOOK_TOLERANCE_SECS",
        "OCR_WEBHOOK_DELIVERY_POLL_SECS",
    ] {
        assert!(ops.contains(var), "{var} in operations.md");
        assert!(env_example.contains(var), "{var} in .env.example");
    }
    for header in ["X-Timestamp", "X-Signature", "X-Event-Id"] {
        assert!(ops.contains(header), "{header}");
    }
    for metric in ["webhook_deliveries", "webhook_verification_failures_total"] {
        assert!(ops.contains(metric), "{metric}");
    }
    // The defaults the guide states are the defaults in the code.
    let cfg = support::test_config(&[]).webhook;
    assert_eq!(
        (
            cfg.enabled,
            cfg.max_body_bytes,
            cfg.tolerance.as_secs(),
            cfg.delivery_poll_interval.as_secs()
        ),
        (false, 65_536, 300, 300)
    );
}
