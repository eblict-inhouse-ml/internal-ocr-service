//! The browser API, `/api/web` (design D3). Everything except `config` and
//! `auth/login` needs a [`WebSession`]; state-changing requests also need the
//! CSRF token. Machine signatures are never consulted here, and there is no
//! sign-up route.

use axum::{
    extract::{Multipart, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::{
    admin::{self, AdminJobPage, AuditPage, AuditQuery, JobsQuery},
    app::AppState,
    audit::{self, Action, Actor, Outcome, Target},
    auth::{
        clients::{self, Admin as ClientAdmin, ClientPatch, ClientView},
        login::{self, LoginRequest},
        session::{self, Role, SessionUser},
        users::{self, Admin as UserAdmin, UserView},
        web::{check_origin, AdminSession, ClientAddr, WebSession},
    },
    error::{ApiError, ApiResult, ErrorCode},
    jobs::{
        events,
        repo::Owner,
        service::{self, Caller, JobPage, ListParams, Submitted, UploadPermit},
        validation::MediaType,
        view::JobView,
    },
};

fn caller(user: &SessionUser, ip: std::net::IpAddr) -> Caller {
    Caller {
        owner: Owner::User(user.user_id),
        actor: Actor::User(user.user_id),
        source_ip: Some(ip),
    }
}

fn admin(user: &SessionUser, ip: std::net::IpAddr) -> UserAdmin {
    UserAdmin {
        user_id: user.user_id,
        source_ip: Some(ip),
    }
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn with_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    no_store(response)
}

// ---- public -----------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PublicConfig {
    max_pages: u32,
    max_upload_bytes: u64,
    accepted_types: Vec<&'static str>,
}

/// The limits the upload screen shows, read at runtime so changing the
/// environment needs no frontend rebuild.
async fn config(State(state): State<AppState>) -> Json<PublicConfig> {
    Json(PublicConfig {
        max_pages: state.config.limits.max_pages,
        max_upload_bytes: state.config.limits.max_upload_bytes,
        accepted_types: MediaType::ACCEPTED.iter().map(|t| t.mime()).collect(),
    })
}

// ---- authentication ---------------------------------------------------

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

#[derive(Serialize)]
struct Me {
    username: String,
    role: Role,
}

async fn login_route(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> ApiResult<Response> {
    check_origin(&headers, &state.config.public_origin)?;
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let req = LoginRequest {
        username: body.username,
        password: SecretString::from(body.password),
    };
    let ok = login::login(&state, req, ip, ua).await?;
    let response = Json(Me {
        username: ok.username,
        role: ok.role,
    })
    .into_response();
    Ok(with_cookie(
        response,
        &session::set_cookie(&ok.session.token),
    ))
}

async fn logout(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    WebSession(user): WebSession,
) -> ApiResult<Response> {
    session::destroy(&state.db, user.session_id).await?;
    let written = audit::record(
        &state.db,
        &Actor::User(user.user_id),
        Action::AuthLogout,
        Some(&Target::user(user.user_id)),
        Some(ip),
        Outcome::Success,
        json!({}),
    )
    .await;
    if let Err(err) = written {
        tracing::error!(error = %err, "cannot write auth.logout audit entry");
    }
    Ok(with_cookie(
        StatusCode::NO_CONTENT.into_response(),
        &session::clear_cookie(),
    ))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionInfo {
    user: SessionUserView,
    csrf_token: String,
}

#[derive(Serialize)]
struct SessionUserView {
    id: Uuid,
    username: String,
    role: Role,
}

async fn session_info(WebSession(user): WebSession) -> Response {
    let body = SessionInfo {
        user: SessionUserView {
            id: user.user_id,
            username: user.username,
            role: user.role,
        },
        csrf_token: user.csrf_token,
    };
    no_store(Json(body).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasswordBody {
    current_password: String,
    new_password: String,
}

/// Changing the password ends every session of the user, this one included.
async fn change_password(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    WebSession(user): WebSession,
    Json(body): Json<PasswordBody>,
) -> ApiResult<Response> {
    users::change_own_password(
        &state.db,
        &state.passwords,
        user.user_id,
        Some(ip),
        &body.current_password,
        &body.new_password,
    )
    .await?;
    Ok(with_cookie(
        StatusCode::NO_CONTENT.into_response(),
        &session::clear_cookie(),
    ))
}

// ---- jobs -------------------------------------------------------------

async fn submit(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    WebSession(user): WebSession,
    multipart: Multipart,
) -> ApiResult<Submitted> {
    let permit = UploadPermit::try_acquire(&state)?;
    service::submit(&state, &caller(&user, ip), permit, multipart).await
}

async fn list_jobs(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    WebSession(user): WebSession,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<JobPage>> {
    service::list(&state, &caller(&user, ip), &params)
        .await
        .map(Json)
}

async fn read_job(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    WebSession(user): WebSession,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<JobView>> {
    service::read(&state, &caller(&user, ip), id)
        .await
        .map(Json)
}

#[derive(Deserialize)]
struct ResultParams {
    format: Option<String>,
}

async fn job_result(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    WebSession(user): WebSession,
    Path(id): Path<Uuid>,
    Query(params): Query<ResultParams>,
) -> ApiResult<Response> {
    let format = params.format.as_deref().unwrap_or("txt");
    service::download(&state, &caller(&user, ip), id, format).await
}

async fn job_events(
    State(state): State<AppState>,
    WebSession(user): WebSession,
    Path(id): Path<Uuid>,
) -> ApiResult<impl IntoResponse> {
    events::stream(&state, Owner::User(user.user_id), id).await
}

// ---- admin: users -----------------------------------------------------

async fn admin_list_users(
    State(state): State<AppState>,
    AdminSession(_): AdminSession,
) -> ApiResult<Json<Vec<UserView>>> {
    users::list(&state.db).await.map(Json)
}

#[derive(Deserialize)]
struct NewUser {
    username: String,
    password: String,
    role: String,
}

fn parse_role(role: &str) -> ApiResult<Role> {
    Role::parse(role).ok_or_else(|| {
        ApiError::new(ErrorCode::ValidationFailed).with_message("The role must be admin or user.")
    })
}

async fn admin_create_user(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    AdminSession(me): AdminSession,
    Json(body): Json<NewUser>,
) -> ApiResult<(StatusCode, Json<UserView>)> {
    let role = parse_role(&body.role)?;
    let user = users::create(
        &state.db,
        &state.passwords,
        &admin(&me, ip),
        &body.username,
        &body.password,
        role,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(user)))
}

#[derive(Deserialize)]
struct ResetBody {
    password: String,
}

async fn admin_reset_password(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    AdminSession(me): AdminSession,
    Path(id): Path<Uuid>,
    Json(body): Json<ResetBody>,
) -> ApiResult<StatusCode> {
    users::reset_password(
        &state.db,
        &state.passwords,
        &admin(&me, ip),
        id,
        &body.password,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserPatch {
    role: Option<String>,
    is_active: Option<bool>,
}

async fn admin_patch_user(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    AdminSession(me): AdminSession,
    Path(id): Path<Uuid>,
    Json(patch): Json<UserPatch>,
) -> ApiResult<Json<UserView>> {
    let by = admin(&me, ip);
    let mut result = None;
    if let Some(role) = patch.role.as_deref() {
        result = Some(users::set_role(&state.db, &by, id, parse_role(role)?).await?);
    }
    if let Some(active) = patch.is_active {
        result = Some(users::set_active(&state.db, &by, id, active).await?);
    }
    result.map(Json).ok_or_else(|| {
        ApiError::new(ErrorCode::ValidationFailed).with_message("Nothing to change.")
    })
}

// ---- admin: machine clients -------------------------------------------

fn client_admin(user: &SessionUser, ip: std::net::IpAddr) -> ClientAdmin {
    ClientAdmin {
        user_id: user.user_id,
        source_ip: Some(ip),
    }
}

/// A client together with its secret, returned only by create and rotate.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IssuedClient {
    #[serde(flatten)]
    client: ClientView,
    secret: String,
}

fn issued(i: clients::Issued) -> IssuedClient {
    use secrecy::ExposeSecret as _;
    IssuedClient {
        client: i.client,
        secret: i.secret.expose_secret().to_owned(),
    }
}

fn with_no_store<T: IntoResponse>(r: T) -> Response {
    no_store(r.into_response())
}

async fn admin_list_clients(
    State(state): State<AppState>,
    AdminSession(_): AdminSession,
) -> ApiResult<Json<Vec<ClientView>>> {
    clients::list(&state.db).await.map(Json)
}

async fn admin_get_client(
    State(state): State<AppState>,
    AdminSession(_): AdminSession,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ClientView>> {
    clients::get(&state.db, id).await.map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewClient {
    name: String,
    #[serde(default)]
    ip_allowlist: Vec<ipnetwork::IpNetwork>,
    rate_limit_per_min: Option<i32>,
}

async fn admin_create_client(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    AdminSession(me): AdminSession,
    Json(body): Json<NewClient>,
) -> ApiResult<Response> {
    let rate = body.rate_limit_per_min.unwrap_or_else(|| {
        i32::try_from(state.config.machine.default_rate_limit_per_min).unwrap_or(60)
    });
    let created = clients::create(
        &state.db,
        &state.config.master_key,
        &client_admin(&me, ip),
        &body.name,
        &body.ip_allowlist,
        rate,
    )
    .await?;
    Ok(with_no_store((StatusCode::CREATED, Json(issued(created)))))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientPatchBody {
    name: Option<String>,
    ip_allowlist: Option<Vec<ipnetwork::IpNetwork>>,
    rate_limit_per_min: Option<i32>,
}

async fn admin_patch_client(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    AdminSession(me): AdminSession,
    Path(id): Path<Uuid>,
    Json(body): Json<ClientPatchBody>,
) -> ApiResult<Json<ClientView>> {
    let patch = ClientPatch {
        name: body.name,
        ip_allowlist: body.ip_allowlist,
        rate_limit_per_min: body.rate_limit_per_min,
    };
    clients::update(&state.db, &client_admin(&me, ip), id, &patch)
        .await
        .map(Json)
}

async fn admin_rotate_client(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    AdminSession(me): AdminSession,
    Path(id): Path<Uuid>,
) -> ApiResult<Response> {
    let grace = state.config.machine.rotation_grace;
    let rotated = clients::rotate(
        &state.db,
        &state.config.master_key,
        &client_admin(&me, ip),
        id,
        grace,
    )
    .await?;
    Ok(with_no_store(Json(issued(rotated))))
}

async fn admin_revoke_client(
    State(state): State<AppState>,
    ClientAddr(ip): ClientAddr,
    AdminSession(me): AdminSession,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ClientView>> {
    clients::revoke(&state.db, &client_admin(&me, ip), id)
        .await
        .map(Json)
}

// ---- admin: jobs and audit --------------------------------------------

async fn admin_jobs(
    State(state): State<AppState>,
    AdminSession(_): AdminSession,
    Query(q): Query<JobsQuery>,
) -> ApiResult<Json<AdminJobPage>> {
    admin::list_jobs(&state.db, &q).await.map(Json)
}

async fn admin_audit(
    State(state): State<AppState>,
    AdminSession(_): AdminSession,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<AuditPage>> {
    admin::list_audit(&state.db, &q).await.map(Json)
}

/// The cached webhook-delivery listing (task 12.4); empty when webhooks are off.
async fn admin_webhook_deliveries(
    State(state): State<AppState>,
    AdminSession(_): AdminSession,
) -> Json<serde_json::Value> {
    let snapshot = state.webhook_deliveries.read().await.clone();
    Json(json!({
        "enabled": state.config.webhook.enabled,
        "snapshot": snapshot,
    }))
}

/// Routes with a request timeout.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/web/config", get(config))
        .route("/api/web/auth/login", post(login_route))
        .route("/api/web/auth/logout", post(logout))
        .route("/api/web/session", get(session_info))
        .route("/api/web/me/password", post(change_password))
        .route("/api/web/jobs", post(submit).get(list_jobs))
        .route("/api/web/jobs/{id}", get(read_job))
        .route("/api/web/jobs/{id}/result", get(job_result))
        .route(
            "/api/web/admin/users",
            get(admin_list_users).post(admin_create_user),
        )
        .route("/api/web/admin/users/{id}", patch(admin_patch_user))
        .route(
            "/api/web/admin/users/{id}/password",
            post(admin_reset_password),
        )
        .route(
            "/api/web/admin/clients",
            get(admin_list_clients).post(admin_create_client),
        )
        .route(
            "/api/web/admin/clients/{id}",
            get(admin_get_client).patch(admin_patch_client),
        )
        .route(
            "/api/web/admin/clients/{id}/rotate",
            post(admin_rotate_client),
        )
        .route(
            "/api/web/admin/clients/{id}/revoke",
            post(admin_revoke_client),
        )
        .route("/api/web/admin/jobs", get(admin_jobs))
        .route("/api/web/admin/audit", get(admin_audit))
        .route(
            "/api/web/admin/webhook-deliveries",
            get(admin_webhook_deliveries),
        )
}

/// Long-lived routes: no request timeout.
pub fn streaming_routes() -> Router<AppState> {
    Router::new().route("/api/web/jobs/{id}/events", get(job_events))
}
