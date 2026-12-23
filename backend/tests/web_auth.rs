//! Tasks 10.2–10.5 and 10.7: sessions, login, CSRF, roles, user admin, `/api/web`.
#![allow(clippy::unwrap_used)]

mod support;

use support::web::*;

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode},
};
use ocr_backend::auth::session;
use serde_json::json;
use sqlx::PgPool;
use support::{multipart_file, TestResponse, MULTIPART_BOUNDARY};
use uuid::Uuid;

// ---- 10.2 sessions ------------------------------------------------------

/// Spec "Successful login", "Cookie attributes", "Token not stored in plaintext".
#[sqlx::test]
async fn login_sets_a_hardened_cookie_and_stores_only_a_hash(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let resp = login_as(&app, "alice", PW).await;
    assert_eq!(resp.status, StatusCode::OK);
    assert_eq!(resp.json(), json!({"username": "alice", "role": "user"}));

    let set = resp
        .headers
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(set.len(), 1);
    let c = &set[0];
    assert!(c.starts_with("__Host-ocr_session="), "{c}");
    for attr in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
        assert!(c.split("; ").any(|a| a == attr), "{attr} in {c}");
    }
    assert!(!c.to_lowercase().contains("domain"), "{c}");
    assert_eq!(resp.header("cache-control"), Some("no-store"));

    let token = cookie_of(&resp).unwrap();
    assert!(token.len() >= 43, "256-bit token");
    let stored: Vec<Vec<u8>> = sqlx::query_scalar("SELECT token_hash FROM sessions")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(stored, [session::hash_token(&token).to_vec()]);
    let leaked: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions s WHERE s::text LIKE $1)")
            .bind(format!("%{token}%"))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!leaked, "the cookie value is not in the sessions table");

    // Each login gets a fresh token.
    let again = cookie_of(&login_as(&app, "alice", PW).await).unwrap();
    assert_ne!(again, token);
}

#[sqlx::test]
async fn session_endpoint_returns_user_and_csrf_token(pool: PgPool) {
    let app = app(&pool, &[]).await;
    let id = seed(&app, "alice", "user").await;
    let b = sign_in(&app, "alice").await;
    let j = b.get(&app, "/api/web/session").await.json();
    assert_eq!(
        j["user"],
        json!({"id": id.to_string(), "username": "alice", "role": "user"})
    );
    assert_eq!(j["csrfToken"].as_str(), b.csrf.as_deref());
}

/// Spec "Idle expiry" and the absolute lifetime.
#[sqlx::test]
async fn idle_and_absolute_expiry(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let b = sign_in(&app, "alice").await;
    assert_eq!(b.get(&app, "/api/web/jobs").await.status, StatusCode::OK);

    sqlx::query("UPDATE sessions SET last_seen_at = now() - interval '31 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let r = b.get(&app, "/api/web/jobs").await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (StatusCode::UNAUTHORIZED, json!("UNAUTHORIZED"))
    );

    let b = sign_in(&app, "alice").await;
    sqlx::query("UPDATE sessions SET expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        b.get(&app, "/api/web/jobs").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        session::purge_expired(&pool, &app.state.config.session)
            .await
            .unwrap(),
        2
    );
}

#[sqlx::test]
async fn last_seen_is_refreshed_at_most_once_a_minute(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let b = sign_in(&app, "alice").await;
    let seen = || {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>("SELECT last_seen_at FROM sessions")
            .fetch_one(&pool)
    };
    let first = seen().await.unwrap();
    b.get(&app, "/api/web/jobs").await;
    assert_eq!(seen().await.unwrap(), first, "not touched within a minute");
    sqlx::query("UPDATE sessions SET last_seen_at = now() - interval '5 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    b.get(&app, "/api/web/jobs").await;
    assert!(seen().await.unwrap() > chrono::Utc::now() - chrono::Duration::seconds(30));
}

/// Spec "Logout".
#[sqlx::test]
async fn logout_invalidates_the_session_for_replay(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let b = sign_in(&app, "alice").await;
    let out = b.post(&app, "/api/web/auth/logout", json!({})).await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    let cleared = out.headers.get("set-cookie").unwrap().to_str().unwrap();
    assert!(
        cleared.contains("Max-Age=0") && cleared.starts_with("__Host-ocr_session=;"),
        "{cleared}"
    );
    assert_eq!(
        b.get(&app, "/api/web/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

/// Spec "User disabled".
#[sqlx::test]
async fn disabling_a_user_ends_their_session(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "root", "admin").await;
    let bob = seed(&app, "bob", "user").await;
    let admin = sign_in(&app, "root").await;
    let b = sign_in(&app, "bob").await;
    assert_eq!(b.get(&app, "/api/web/session").await.status, StatusCode::OK);

    let r = admin
        .send(
            &app,
            Method::PATCH,
            &format!("/api/web/admin/users/{bob}"),
            Some(json!({"isActive": false})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        b.get(&app, "/api/web/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&app, "bob", PW).await.status,
        StatusCode::UNAUTHORIZED
    );

    // Re-enabling does not resurrect the old session.
    admin
        .send(
            &app,
            Method::PATCH,
            &format!("/api/web/admin/users/{bob}"),
            Some(json!({"isActive": true})),
        )
        .await;
    assert_eq!(
        b.get(&app, "/api/web/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(login_as(&app, "bob", PW).await.status, StatusCode::OK);
}

#[sqlx::test]
async fn changing_your_password_ends_all_your_sessions(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let (one, two) = (sign_in(&app, "alice").await, sign_in(&app, "alice").await);

    let wrong = one
        .post(
            &app,
            "/api/web/me/password",
            json!({"currentPassword": "nope-nope-nope", "newPassword": "a brand new passphrase"}),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    let weak = one
        .post(
            &app,
            "/api/web/me/password",
            json!({"currentPassword": PW, "newPassword": "password1234"}),
        )
        .await;
    assert_eq!(
        (weak.status, weak.json()["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("WEAK_PASSWORD"))
    );
    assert_eq!(
        one.get(&app, "/api/web/session").await.status,
        StatusCode::OK,
        "failures keep the session"
    );

    let ok = one
        .post(
            &app,
            "/api/web/me/password",
            json!({"currentPassword": PW, "newPassword": "a brand new passphrase"}),
        )
        .await;
    assert_eq!(ok.status, StatusCode::NO_CONTENT);
    for b in [&one, &two] {
        assert_eq!(
            b.get(&app, "/api/web/session").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        login_as(&app, "alice", PW).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&app, "alice", "a brand new passphrase")
            .await
            .status,
        StatusCode::OK
    );
    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_log WHERE action = 'auth.password_change'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(actions.len(), 1);
}

// ---- 10.3 login ---------------------------------------------------------

/// Spec "Unknown user": indistinguishable from a wrong password or a disabled account.
#[sqlx::test]
async fn failures_are_indistinguishable(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let off = seed(&app, "off", "user").await;
    sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
        .bind(off)
        .execute(&pool)
        .await
        .unwrap();

    let cases = [
        login_as(&app, "alice", "wrong password entirely").await,
        login_as(&app, "nobody", PW).await,
        login_as(&app, "off", PW).await,
    ];
    for r in &cases {
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert!(r.headers.get("set-cookie").is_none());
    }
    let bodies: Vec<_> = cases.iter().map(without_request_id).collect();
    assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");
    assert_eq!(bodies[0]["code"], "INVALID_CREDENTIALS");
}

/// Spec "Repeated failures": locked even with the correct password.
#[sqlx::test]
async fn five_failures_lock_the_username(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    for _ in 0..4 {
        assert_eq!(
            login_as(&app, "alice", "bad password here").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let fifth = login_as(&app, "alice", "bad password here").await;
    assert_eq!(
        fifth.status,
        StatusCode::UNAUTHORIZED,
        "the failure that trips the lock still answers 401"
    );

    let locked = login_as(&app, "alice", PW).await;
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(locked.json()["code"], "RATE_LIMITED");
    let wait: u64 = locked.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=31).contains(&wait), "{wait}");
    assert!(locked.headers.get("set-cookie").is_none());

    // Backoff over: the right password works and clears the counter.
    sqlx::query("UPDATE users SET locked_until = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(login_as(&app, "alice", PW).await.status, StatusCode::OK);
    let failed: i32 = sqlx::query_scalar("SELECT failed_logins FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(failed, 0);

    // Failing again after a lock doubles the delay.
    for _ in 0..5 {
        login_as(&app, "alice", "bad password here").await;
    }
    sqlx::query("UPDATE users SET locked_until = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    login_as(&app, "alice", "bad password here").await;
    let secs: f64 =
        sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM (locked_until - now()))::float8 FROM users")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        (50.0..=60.5).contains(&secs),
        "second lock is 60 s, got {secs}"
    );
}

/// The 429 must not reveal which usernames exist.
#[sqlx::test]
async fn unknown_usernames_lock_the_same_way(pool: PgPool) {
    let app = app(&pool, &[]).await;
    for _ in 0..5 {
        assert_eq!(
            login_as(&app, "ghost", PW).await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        login_as(&app, "ghost", PW).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[sqlx::test]
async fn per_ip_attempts_are_limited(pool: PgPool) {
    let app = app(&pool, &[("LOGIN_MAX_FAILURES", "1000")]).await;
    for i in 0..20 {
        let r = login_as(&app, &format!("user{i}"), PW).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    let r = login_as(&app, "user21", PW).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.header("retry-after").is_some());
}

/// Spec "Failed login audited": no password in the audit trail.
#[sqlx::test]
async fn login_attempts_are_audited_without_the_password(pool: PgPool) {
    let app = app(&pool, &[]).await;
    let id = seed(&app, "alice", "user").await;
    let secret = "do-not-store-this-pw-123";
    login_as(&app, "alice", secret).await;
    login_as(&app, "alice", PW).await;

    let rows: Vec<(String, String, String, Option<String>, String)> = sqlx::query_as(
        "SELECT action, outcome, actor_kind, actor_id, target_id FROM audit_log ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows[0],
        (
            "auth.login".into(),
            "failure".into(),
            "anonymous".into(),
            None,
            "alice".into()
        )
    );
    assert_eq!(
        rows[1],
        (
            "auth.login".into(),
            "success".into(),
            "user".into(),
            Some(id.to_string()),
            id.to_string()
        )
    );
    let dump: String = sqlx::query_scalar("SELECT string_agg(a::text, ' ') FROM audit_log a")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!dump.contains(secret) && !dump.contains(PW), "{dump}");
}

// ---- 10.4 CSRF ----------------------------------------------------------

/// Spec "Missing CSRF token", "Cross-origin request".
#[sqlx::test]
async fn csrf_protection_on_unsafe_methods(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "root", "admin").await;
    let b = sign_in(&app, "root").await;
    let body = json!({"currentPassword": PW, "newPassword": "x"});
    let uri = "/api/web/me/password";
    let csrf = |r: &TestResponse| (r.status, r.json()["code"].clone());
    let denied = (StatusCode::FORBIDDEN, json!("CSRF_FAILED"));

    // Missing token.
    let mut req = b.req(Method::POST, uri, Some(body.clone()));
    req.headers_mut().remove("x-csrf-token");
    assert_eq!(csrf(&support::send(&app.router, req).await), denied);
    // Wrong token.
    let wrong = Browser {
        csrf: Some("x".repeat(43)),
        ..b.clone()
    };
    assert_eq!(csrf(&wrong.post(&app, uri, body.clone()).await), denied);
    // Cross-origin, with a valid token.
    let mut req = b.req(Method::POST, uri, Some(body.clone()));
    req.headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    assert_eq!(csrf(&support::send(&app.router, req).await), denied);
    // Neither Origin nor Sec-Fetch-Site.
    let mut req = b.req(Method::POST, uri, Some(body.clone()));
    req.headers_mut().remove("origin");
    assert_eq!(csrf(&support::send(&app.router, req).await), denied);
    // No Origin, but the browser says same-origin.
    let mut req = b.req(
        Method::POST,
        uri,
        Some(json!({"currentPassword": "wrong wrong wrong", "newPassword": "x"})),
    );
    req.headers_mut().remove("origin");
    req.headers_mut()
        .insert("sec-fetch-site", "same-origin".parse().unwrap());
    let r = support::send(&app.router, req).await;
    assert_eq!(
        r.status,
        StatusCode::UNAUTHORIZED,
        "passes CSRF, then fails on the wrong password: {}",
        r.text()
    );
    // Safe methods need no token.
    assert_eq!(
        Browser {
            csrf: None,
            ..b.clone()
        }
        .get(&app, "/api/web/jobs")
        .await
        .status,
        StatusCode::OK
    );
    // A token alone, without a session, is a plain 401.
    let anon = Browser {
        cookie: None,
        csrf: b.csrf.clone(),
    };
    assert_eq!(
        anon.post(&app, uri, body).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn login_requires_a_same_origin_request(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    let mut req = Browser::default().req(
        Method::POST,
        "/api/web/auth/login",
        Some(json!({"username": "alice", "password": PW})),
    );
    req.headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    let r = support::send(&app.router, req).await;
    assert_eq!(
        (r.status, r.json()["code"].clone()),
        (StatusCode::FORBIDDEN, json!("CSRF_FAILED"))
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

// ---- 10.5 roles and user admin -----------------------------------------

/// Spec "Non-admin hits admin endpoint".
#[sqlx::test]
async fn non_admins_are_forbidden_from_admin_endpoints(pool: PgPool) {
    let app = app(&pool, &[]).await;
    let target = seed(&app, "target", "user").await;
    seed(&app, "alice", "user").await;
    let b = sign_in(&app, "alice").await;
    let new = json!({"username": "eve", "password": PW, "role": "admin"});
    let cases = [
        (Method::GET, "/api/web/admin/users".to_owned(), None),
        (Method::POST, "/api/web/admin/users".to_owned(), Some(new)),
        (
            Method::PATCH,
            format!("/api/web/admin/users/{target}"),
            Some(json!({"role": "admin"})),
        ),
        (
            Method::POST,
            format!("/api/web/admin/users/{target}/password"),
            Some(json!({"password": PW})),
        ),
    ];
    for (method, uri, body) in cases {
        let r = b.send(&app, method.clone(), &uri, body).await;
        assert_eq!(
            (r.status, r.json()["code"].clone()),
            (StatusCode::FORBIDDEN, json!("FORBIDDEN")),
            "{method} {uri}"
        );
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2);
}

/// Spec "Weak password rejected", "Hash only", and the admin flows.
#[sqlx::test]
async fn admin_manages_users(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "root", "admin").await;
    let admin = sign_in(&app, "root").await;

    let weak = admin
        .post(
            &app,
            "/api/web/admin/users",
            json!({"username": "bob", "password": "password1234", "role": "user"}),
        )
        .await;
    assert_eq!(
        (weak.status, weak.json()["code"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("WEAK_PASSWORD"))
    );
    let bad_role = admin
        .post(
            &app,
            "/api/web/admin/users",
            json!({"username": "bob", "password": PW, "role": "root"}),
        )
        .await;
    assert_eq!(bad_role.status, StatusCode::UNPROCESSABLE_ENTITY);
    let bad_name = admin
        .post(
            &app,
            "/api/web/admin/users",
            json!({"username": "b o b", "password": PW, "role": "user"}),
        )
        .await;
    assert_eq!(bad_name.status, StatusCode::UNPROCESSABLE_ENTITY);

    let created = admin
        .post(
            &app,
            "/api/web/admin/users",
            json!({"username": "Bob", "password": PW, "role": "user"}),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let bob = created.json()["id"].as_str().unwrap().to_owned();
    assert!(!created.text().contains("hash") && !created.text().contains("argon2"));
    let dup = admin
        .post(
            &app,
            "/api/web/admin/users",
            json!({"username": "bob", "password": PW, "role": "user"}),
        )
        .await;
    assert_eq!(
        dup.status,
        StatusCode::CONFLICT,
        "usernames are case-insensitive"
    );

    let hashes: Vec<String> = sqlx::query_scalar("SELECT password_hash FROM users")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(hashes.iter().all(|h| h.starts_with("$argon2id$")));

    // Reset: old sessions end, old password stops working.
    let b = sign_in(&app, "bob").await;
    let reset = admin
        .post(
            &app,
            &format!("/api/web/admin/users/{bob}/password"),
            json!({"password": "another long passphrase"}),
        )
        .await;
    assert_eq!(reset.status, StatusCode::NO_CONTENT);
    assert_eq!(
        b.get(&app, "/api/web/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&app, "bob", PW).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        login_as(&app, "bob", "another long passphrase")
            .await
            .status,
        StatusCode::OK
    );
    let weak_reset = admin
        .post(
            &app,
            &format!("/api/web/admin/users/{bob}/password"),
            json!({"password": "short"}),
        )
        .await;
    assert_eq!(weak_reset.status, StatusCode::UNPROCESSABLE_ENTITY);

    // Role change, listing.
    let promoted = admin
        .send(
            &app,
            Method::PATCH,
            &format!("/api/web/admin/users/{bob}"),
            Some(json!({"role": "admin"})),
        )
        .await;
    assert_eq!(promoted.json()["role"], "admin");
    let list = admin.get(&app, "/api/web/admin/users").await.json();
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["username"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Bob", "root"]);
    assert_eq!(
        admin
            .send(
                &app,
                Method::PATCH,
                &format!("/api/web/admin/users/{}", Uuid::now_v7()),
                Some(json!({"role": "user"}))
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        admin
            .send(
                &app,
                Method::PATCH,
                &format!("/api/web/admin/users/{bob}"),
                Some(json!({}))
            )
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let actions: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'user.%' ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        actions,
        ["user.create", "user.password_reset", "user.role_change"]
    );
}

/// Spec "Last admin protected".
#[sqlx::test]
async fn the_last_admin_cannot_be_demoted_or_disabled(pool: PgPool) {
    let app = app(&pool, &[]).await;
    let root = seed(&app, "root", "admin").await;
    let admin = sign_in(&app, "root").await;
    let uri = format!("/api/web/admin/users/{root}");
    for patch in [json!({"role": "user"}), json!({"isActive": false})] {
        let r = admin.send(&app, Method::PATCH, &uri, Some(patch)).await;
        assert_eq!(
            (r.status, r.json()["code"].clone()),
            (StatusCode::CONFLICT, json!("LAST_ADMIN"))
        );
    }
    assert_eq!(
        admin.get(&app, "/api/web/session").await.status,
        StatusCode::OK
    );

    // With a second admin, one of them may step down; the other then cannot.
    let second = seed(&app, "second", "admin").await;
    let r = admin
        .send(&app, Method::PATCH, &uri, Some(json!({"role": "user"})))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let other = sign_in(&app, "second").await;
    let r = other
        .send(
            &app,
            Method::PATCH,
            &format!("/api/web/admin/users/{second}"),
            Some(json!({"isActive": false})),
        )
        .await;
    assert_eq!(r.json()["code"], "LAST_ADMIN");
    // Disabled admins do not count as admins.
    let r = other
        .send(
            &app,
            Method::PATCH,
            &uri,
            Some(json!({"role": "admin", "isActive": false})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = other
        .send(
            &app,
            Method::PATCH,
            &format!("/api/web/admin/users/{second}"),
            Some(json!({"role": "user"})),
        )
        .await;
    assert_eq!(r.json()["code"], "LAST_ADMIN");
}

// ---- 10.7 /api/web ------------------------------------------------------

/// Spec "Limit change reflected": `/config` reads the environment at startup.
#[sqlx::test]
async fn config_reflects_the_environment_and_is_public(pool: PgPool) {
    let app = app(&pool, &[("OCR_MAX_PAGES", "10")]).await;
    let r = Browser::default().get(&app, "/api/web/config").await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(j["maxPages"], 10);
    assert_eq!(j["maxUploadBytes"], 26_214_400);
    assert_eq!(
        j["acceptedTypes"],
        json!(["application/pdf", "image/png", "image/jpeg", "image/tiff"])
    );
    assert!(!r.text().to_lowercase().contains("key") && !r.text().contains("secret"));
}

/// Spec "Unauthenticated access" and "Machine signature alone".
#[sqlx::test]
async fn web_routes_need_a_session_and_ignore_machine_signatures(pool: PgPool) {
    let app = app(&pool, &[]).await;
    let admin = ocr_backend::auth::clients::Admin {
        user_id: support::test_user(&pool, "root").await,
        source_ip: None,
    };
    let issued = ocr_backend::auth::clients::create(
        &pool,
        &ocr_backend::config::MasterKey::from_bytes([7; 32]),
        &admin,
        "c",
        &[],
        600,
    )
    .await
    .unwrap();
    use secrecy::ExposeSecret as _;

    for uri in [
        "/api/web/jobs",
        "/api/web/session",
        "/api/web/admin/users",
        "/api/web/jobs/x",
    ] {
        let r = Browser::default().get(&app, uri).await;
        assert_eq!(
            (r.status, r.json()["code"].clone()),
            (StatusCode::UNAUTHORIZED, json!("UNAUTHORIZED")),
            "{uri}"
        );
        let signed = support::signed_request(
            &issued.client.client_id,
            issued.secret.expose_secret(),
            "GET",
            uri,
            None,
            vec![],
        );
        let r = support::send(&app.router, signed).await;
        assert_eq!(
            r.status,
            StatusCode::UNAUTHORIZED,
            "machine signature on {uri}"
        );
    }
}

/// Spec "No self-registration".
#[sqlx::test]
async fn there_is_no_sign_up_route(pool: PgPool) {
    let app = app(&pool, &[]).await;
    let b = Browser::default();
    for uri in [
        "/api/web/auth/register",
        "/api/web/auth/signup",
        "/api/web/register",
        "/api/web/users",
        "/api/web/me",
    ] {
        let r = b
            .post(&app, uri, json!({"username": "eve", "password": PW}))
            .await;
        assert!(
            matches!(
                r.status,
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{uri}: {}",
            r.status
        );
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

fn multipart_req(b: &Browser, data: Vec<u8>) -> Request<Body> {
    let mut req = Request::post("/api/web/jobs")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}"),
        )
        .header("origin", ORIGIN)
        .header("x-csrf-token", b.csrf.clone().unwrap())
        .header(
            "cookie",
            format!("{}={}", session::COOKIE_NAME, b.cookie.clone().unwrap()),
        )
        .body(Body::from(data))
        .unwrap();
    req.extensions_mut().insert(ConnectInfo(
        "10.20.1.5:4000".parse::<std::net::SocketAddr>().unwrap(),
    ));
    req
}

#[sqlx::test]
async fn users_submit_and_read_only_their_own_jobs(pool: PgPool) {
    let app = app(&pool, &[]).await;
    seed(&app, "alice", "user").await;
    seed(&app, "mallory", "user").await;
    let (alice, mallory) = (sign_in(&app, "alice").await, sign_in(&app, "mallory").await);

    // No CSRF header → refused before anything is read.
    let mut req = multipart_req(
        &alice,
        multipart_file("a.png", &support::fixture("image.png")),
    );
    req.headers_mut().remove("x-csrf-token");
    assert_eq!(
        support::send(&app.router, req).await.status,
        StatusCode::FORBIDDEN
    );

    let resp = support::send(
        &app.router,
        multipart_req(
            &alice,
            multipart_file("a.png", &support::fixture("image.png")),
        ),
    )
    .await;
    assert_eq!(resp.status, StatusCode::ACCEPTED, "{}", resp.text());
    let id = resp.json()["id"].as_str().unwrap().to_owned();

    let mine = alice.get(&app, &format!("/api/web/jobs/{id}")).await;
    assert_eq!(mine.status, StatusCode::OK);
    assert!(mine.json().get("traceId").is_none());
    assert_eq!(
        alice.get(&app, "/api/web/jobs").await.json()["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for uri in [
        format!("/api/web/jobs/{id}"),
        format!("/api/web/jobs/{id}/result"),
        format!("/api/web/jobs/{id}/events"),
    ] {
        let r = mallory.get(&app, &uri).await;
        assert_eq!(
            (r.status, r.json()["code"].clone()),
            (StatusCode::NOT_FOUND, json!("JOB_NOT_FOUND")),
            "{uri}"
        );
    }
    assert_eq!(
        mallory.get(&app, "/api/web/jobs").await.json()["jobs"],
        json!([])
    );
    let (kind, owner): (String, Option<String>) =
        sqlx::query_as("SELECT actor_kind, actor_id FROM audit_log WHERE action = 'job.submit'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kind, "user");
    assert!(owner.is_some());
}
