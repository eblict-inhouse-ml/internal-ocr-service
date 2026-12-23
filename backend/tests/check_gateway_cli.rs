//! Task 6.7: the `check-gateway` binary prints one word and never a credential.
#![allow(clippy::unwrap_used)]

use std::{io::Write, process::Command};

use fake_gateway::{FakeGateway, FakeGatewayConfig};

const KEY: &str = "cli-test-key-must-not-print";
const SECRET: &str = "cli-test-secret-must-not-print";
const BASIC: &str = "cli-proxy-user:cli-proxy-pass-must-not-print";

fn run(base_url: &str) -> (Option<i32>, String, String) {
    run_with(base_url, &[])
}

fn run_with(base_url: &str, extra: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ocr-backend"))
        .arg("check-gateway")
        .env_clear()
        .env("OCR_GATEWAY_BASE_URL", base_url)
        .env("OCR_GATEWAY_API_KEY", KEY)
        .env("OCR_GATEWAY_API_SECRET", SECRET)
        .env("OCR_GATEWAY_CONNECT_TIMEOUT_SECS", "2")
        .envs(extra.iter().copied())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn assert_no_credentials(stdout: &str, stderr: &str) {
    for text in [stdout, stderr] {
        assert!(!text.contains(KEY) && !text.contains(SECRET), "{text}");
        assert!(!text.contains("cli-proxy-pass"), "{text}");
    }
}

/// Task 18.1: the compose path, a secret file holding `username:password`, gets
/// through a Basic-auth proxy; without it the same proxy reports `AUTH`.
#[tokio::test(flavor = "multi_thread")]
async fn basic_auth_file_passes_the_proxy() {
    let fake = FakeGateway::start(FakeGatewayConfig {
        api_key: KEY.into(),
        api_secret: SECRET.into(),
        basic_auth: Some(BASIC.into()),
        ..FakeGatewayConfig::default()
    })
    .await;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    writeln!(file, "{BASIC}").unwrap();
    let path = file.path().display().to_string();
    let url = fake.base_url();
    let (code, stdout, stderr) = tokio::task::spawn_blocking(move || {
        let insecure = ("OCR_GATEWAY_ALLOW_INSECURE", "true");
        let with = run_with(&url, &[insecure, ("OCR_GATEWAY_BASIC_AUTH_FILE", &path)]);
        let without = run_with(&url, &[insecure]);
        (with, without)
    })
    .await
    .map(|(with, without)| {
        assert_eq!(without.1, "AUTH\n", "{}", without.2);
        assert_no_credentials(&without.1, &without.2);
        with
    })
    .unwrap();
    assert_eq!(stdout, "OK\n", "{stderr}");
    assert_eq!(code, Some(0));
    assert_no_credentials(&stdout, &stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_http_server_reports_tls() {
    // The fake speaks plain HTTP, so an https:// handshake against it fails.
    let fake = FakeGateway::start(FakeGatewayConfig::default()).await;
    let url = format!("https://{}/dev", fake.addr());
    let (code, stdout, stderr) = tokio::task::spawn_blocking(move || run(&url))
        .await
        .unwrap();
    assert_eq!(stdout, "TLS\n");
    assert_eq!(stderr, "");
    assert_eq!(code, Some(1));
    assert_no_credentials(&stdout, &stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_port_reports_network() {
    let (code, stdout, stderr) = tokio::task::spawn_blocking(|| run("https://127.0.0.1:1/dev"))
        .await
        .unwrap();
    assert_eq!(stdout, "NETWORK\n");
    assert_eq!(stderr, "");
    assert_eq!(code, Some(1));
    assert_no_credentials(&stdout, &stderr);
}

#[test]
fn invalid_config_names_variables_without_values() {
    let out = Command::new(env!("CARGO_BIN_EXE_ocr-backend"))
        .arg("check-gateway")
        .env_clear()
        .env("OCR_GATEWAY_BASE_URL", "http://insecure.example")
        .env("OCR_GATEWAY_API_KEY", KEY)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr.contains("OCR_GATEWAY_BASE_URL"));
    assert!(stderr.contains("OCR_GATEWAY_API_SECRET"));
    assert!(out.stdout.is_empty());
    assert_no_credentials("", &stderr);
}
