//! `docs/openapi.json` is generated from the handlers; this keeps it current.
//! Regenerate with `make openapi`.

use ocr_backend::http::v1::openapi_json;

#[test]
fn committed_spec_matches_the_code() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/openapi.json");
    let committed = std::fs::read_to_string(path).expect("docs/openapi.json exists");
    let generated = openapi_json().expect("renders");
    assert_eq!(
        committed.trim_end(),
        generated.trim_end(),
        "docs/openapi.json is stale: run `make openapi`"
    );
}

#[test]
fn spec_covers_every_machine_route() {
    let spec: serde_json::Value = serde_json::from_str(&openapi_json().expect("renders")).unwrap();
    let paths = spec["paths"].as_object().expect("paths");
    for p in [
        "/api/v1/jobs",
        "/api/v1/jobs/{id}",
        "/api/v1/jobs/{id}/result",
        "/api/v1/jobs/{id}/events",
    ] {
        assert!(paths.contains_key(p), "missing {p}");
    }
    assert!(paths["/api/v1/jobs"]["post"].is_object());
    assert!(paths["/api/v1/jobs"]["get"].is_object());
}
