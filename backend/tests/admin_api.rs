//! Tasks 11.1–11.2: machine-client admin endpoints, all-jobs and audit views.
#![allow(clippy::unwrap_used)]

mod support;

use axum::http::{Method, StatusCode};
use ocr_backend::{
    jobs::repo::{self, NewJob, Owner},
    jobs::validation::MediaType,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use support::web::*;

async fn admin_browser(app: &App) -> Browser {
    seed(app, "root", "admin").await;
    sign_in(app, "root").await
}

/// Spec "Secret shown once": only the create (and rotate) response carries it.
#[sqlx::test]
async fn the_secret_appears_only_in_the_create_response(pool: sqlx::PgPool) {
    let app = app(&pool, &[]).await;
    let admin = admin_browser(&app).await;

    let created = admin
        .post(
            &app,
            "/api/web/admin/clients",
            json!({"name": "billing", "ipAllowlist": ["10.20.0.0/16"], "rateLimitPerMin": 30}),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    assert_eq!(created.header("cache-control"), Some("no-store"));
    let c = created.json();
    let (id, secret) = (
        c["id"].as_str().unwrap().to_owned(),
        c["secret"].as_str().unwrap().to_owned(),
    );
    assert!(c["clientId"].as_str().unwrap().starts_with("oc_"));
    assert_eq!(
        (
            c["name"].clone(),
            c["rateLimitPerMin"].clone(),
            c["ipAllowlist"].clone()
        ),
        (json!("billing"), json!(30), json!(["10.20.0.0/16"]))
    );
    assert_eq!(secret.len(), 43);

    // Every other read: no secret.
    let reads = [
        admin.get(&app, "/api/web/admin/clients").await,
        admin
            .get(&app, &format!("/api/web/admin/clients/{id}"))
            .await,
        admin
            .send(
                &app,
                Method::PATCH,
                &format!("/api/web/admin/clients/{id}"),
                Some(json!({"name": "billing 2"})),
            )
            .await,
        admin
            .post(
                &app,
                &format!("/api/web/admin/clients/{id}/revoke"),
                json!({}),
            )
            .await,
    ];
    for r in &reads {
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert!(!r.text().contains(&secret), "secret leaked: {}", r.text());
        assert!(
            !r.text().to_lowercase().contains("\"secret\""),
            "{}",
            r.text()
        );
    }
    assert_eq!(reads[0].json().as_array().unwrap().len(), 1);
    assert_eq!(reads[2].json()["name"], "billing 2");
    assert_eq!(reads[3].json()["isActive"], false);
    // The audit trail has no secret either.
    let audit: String = sqlx::query_scalar("SELECT string_agg(a::text, ' ') FROM audit_log a")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!audit.contains(&secret));
}

#[sqlx::test]
async fn create_defaults_validation_and_rotation(pool: sqlx::PgPool) {
    let app = app(&pool, &[("MACHINE_DEFAULT_RATE_LIMIT_PER_MIN", "45")]).await;
    let admin = admin_browser(&app).await;

    let c = admin
        .post(&app, "/api/web/admin/clients", json!({"name": "defaults"}))
        .await
        .json();
    assert_eq!(
        (c["rateLimitPerMin"].clone(), c["ipAllowlist"].clone()),
        (json!(45), json!([]))
    );
    let id = c["id"].as_str().unwrap().to_owned();

    for body in [
        json!({"name": ""}),
        json!({"name": "x", "rateLimitPerMin": 0}),
        json!({"name": "x", "ipAllowlist": ["nonsense"]}),
        json!({}),
    ] {
        let r = admin
            .post(&app, "/api/web/admin/clients", body.clone())
            .await;
        assert!(
            matches!(
                r.status,
                StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST
            ),
            "{body}: {}",
            r.status
        );
    }

    let rotated = admin
        .post(
            &app,
            &format!("/api/web/admin/clients/{id}/rotate"),
            json!({}),
        )
        .await;
    assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.text());
    assert_eq!(rotated.header("cache-control"), Some("no-store"));
    assert_ne!(rotated.json()["secret"], c["secret"]);
    assert_eq!(rotated.json()["clientId"], c["clientId"]);
    assert_eq!(
        admin
            .get(
                &app,
                "/api/web/admin/clients/00000000-0000-0000-0000-000000000000"
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let revoked = admin
        .post(
            &app,
            &format!("/api/web/admin/clients/{id}/revoke"),
            json!({}),
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK);
    let again = admin
        .post(
            &app,
            &format!("/api/web/admin/clients/{id}/rotate"),
            json!({}),
        )
        .await;
    assert_eq!(
        again.status,
        StatusCode::CONFLICT,
        "a revoked client cannot be rotated"
    );
}

/// Spec "Admin views audit log" and the 403 for non-admins.
#[sqlx::test]
async fn audit_filters_and_pagination(pool: sqlx::PgPool) {
    let app = app(&pool, &[]).await;
    let root = seed(&app, "root", "admin").await;
    let admin = sign_in(&app, "root").await;
    let mut ids = Vec::new();
    for n in 0..3 {
        let c = admin
            .post(
                &app,
                "/api/web/admin/clients",
                json!({"name": format!("c{n}")}),
            )
            .await
            .json();
        ids.push(c["id"].as_str().unwrap().to_owned());
    }
    admin
        .post(
            &app,
            &format!("/api/web/admin/clients/{}/revoke", ids[0]),
            json!({}),
        )
        .await;
    admin
        .post(
            &app,
            &format!("/api/web/admin/clients/{}/revoke", ids[2]),
            json!({}),
        )
        .await;

    let revokes = admin
        .get(&app, "/api/web/admin/audit?action=client.revoke")
        .await
        .json();
    let entries = revokes["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{revokes}");
    for e in entries {
        assert_eq!(
            (
                e["action"].clone(),
                e["outcome"].clone(),
                e["actorKind"].clone()
            ),
            (json!("client.revoke"), json!("success"), json!("user"))
        );
        assert_eq!(e["actorId"], root.to_string());
        assert_eq!(e["targetKind"], "client");
        assert!(e["targetId"].as_str().unwrap().starts_with("oc_"));
        assert!(e["at"].is_string() && e["id"].is_i64());
    }
    assert!(
        entries[0]["id"].as_i64() > entries[1]["id"].as_i64(),
        "newest first"
    );
    assert!(revokes["nextCursor"].is_null());

    // Actor and time-range filters.
    let by_actor = admin
        .get(
            &app,
            &format!("/api/web/admin/audit?actor={root}&action=client.create"),
        )
        .await
        .json();
    assert_eq!(by_actor["entries"].as_array().unwrap().len(), 3);
    let none = admin
        .get(&app, "/api/web/admin/audit?actor=somebody-else")
        .await
        .json();
    assert_eq!(none["entries"], json!([]));
    let future = admin
        .get(&app, "/api/web/admin/audit?from=2999-01-01T00:00:00Z")
        .await
        .json();
    assert_eq!(future["entries"], json!([]));
    let past = admin
        .get(&app, "/api/web/admin/audit?to=2000-01-01T00:00:00Z")
        .await
        .json();
    assert_eq!(past["entries"], json!([]));
    let window = admin.get(&app, "/api/web/admin/audit?from=2000-01-01T00:00:00Z&to=2999-01-01T00:00:00Z&action=client.revoke").await.json();
    assert_eq!(window["entries"].as_array().unwrap().len(), 2);

    // Pagination walks every entry exactly once.
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (mut seen, mut uri) = (Vec::new(), "/api/web/admin/audit?limit=3".to_owned());
    loop {
        let page = admin.get(&app, &uri).await.json();
        seen.extend(
            page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_i64().unwrap()),
        );
        match page["nextCursor"].as_i64() {
            Some(c) => uri = format!("/api/web/admin/audit?limit=3&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(i64::try_from(seen.len()).unwrap(), total);
    assert!(seen.windows(2).all(|w| w[0] > w[1]));

    for bad in ["action=not.an.action", "from=yesterday", "limit=x"] {
        assert_eq!(
            admin
                .get(&app, &format!("/api/web/admin/audit?{bad}"))
                .await
                .status,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[sqlx::test]
async fn all_jobs_view_shows_metadata_for_every_owner(pool: sqlx::PgPool) {
    let app = app(&pool, &[]).await;
    let admin = admin_browser(&app).await;
    let alice = Owner::User(seed(&app, "alice", "user").await);
    let client_row = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO machine_clients (id, client_id, name, rate_limit_per_min) VALUES ($1, 'oc_ABCDEFGHijklmnop', 'billing', 60)")
        .bind(client_row).execute(&pool).await.unwrap();
    let mut created = Vec::new();
    for (i, owner) in [alice, Owner::Client(client_row), alice]
        .into_iter()
        .enumerate()
    {
        let id = repo::insert(
            &pool,
            &NewJob {
                owner,
                filename: &format!("doc-{i}.pdf"),
                media_type: MediaType::Pdf,
                size_bytes: 10,
                pages: 2,
                handwritten: false,
            },
        )
        .await
        .unwrap();
        repo::record_upload(&pool, id, &format!("SECRET-TRACE-{i}"), Some("PROJ-9"))
            .await
            .unwrap();
        created.push(id);
    }

    let page = admin.get(&app, "/api/web/admin/jobs?limit=2").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    let first = page.json();
    let jobs = first["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["id"], created[2].to_string());
    assert_eq!(jobs[0]["owner"], json!({"kind": "user", "name": "alice"}));
    assert_eq!(
        jobs[1]["owner"],
        json!({"kind": "client", "name": "oc_ABCDEFGHijklmnop"})
    );
    assert_eq!(
        (jobs[0]["pages"].clone(), jobs[0]["status"].clone()),
        (json!(2), json!("processing"))
    );
    for forbidden in ["SECRET-TRACE", "PROJ-9", "traceId", "projectId"] {
        assert!(
            !page.text().contains(forbidden),
            "{forbidden} in {}",
            page.text()
        );
    }

    let next = first["nextCursor"].as_str().unwrap();
    let rest = admin
        .get(&app, &format!("/api/web/admin/jobs?limit=2&cursor={next}"))
        .await
        .json();
    assert_eq!(rest["jobs"].as_array().unwrap().len(), 1);
    assert!(rest["nextCursor"].is_null());

    let done = admin
        .get(&app, "/api/web/admin/jobs?status=completed")
        .await
        .json();
    assert_eq!(done["jobs"], json!([]));
    assert_eq!(
        admin
            .get(&app, "/api/web/admin/jobs?status=nope")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
}

#[sqlx::test]
async fn non_admins_get_403_on_every_admin_view(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let b = sign_in(&app, "alice").await;
    let id = "00000000-0000-0000-0000-000000000000";
    let cases: Vec<(Method, String, Option<Value>)> = vec![
        (Method::GET, "/api/web/admin/clients".into(), None),
        (
            Method::POST,
            "/api/web/admin/clients".into(),
            Some(json!({"name": "x"})),
        ),
        (Method::GET, format!("/api/web/admin/clients/{id}"), None),
        (
            Method::PATCH,
            format!("/api/web/admin/clients/{id}"),
            Some(json!({"name": "x"})),
        ),
        (
            Method::POST,
            format!("/api/web/admin/clients/{id}/rotate"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/api/web/admin/clients/{id}/revoke"),
            Some(json!({})),
        ),
        (Method::GET, "/api/web/admin/jobs".into(), None),
        (Method::GET, "/api/web/admin/audit".into(), None),
    ];
    for (method, uri, body) in cases {
        let r = b.send(&app, method.clone(), &uri, body).await;
        assert_eq!(
            (r.status, r.json()["code"].clone()),
            (StatusCode::FORBIDDEN, json!("FORBIDDEN")),
            "{method} {uri}"
        );
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM machine_clients")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}
