//! The machine API, `/api/v1` (design D3): job submit, list, read, status
//! stream, and result download. Every route sits behind
//! [`auth::machine::authenticate`]; a session cookie is never consulted.

use axum::{
    extract::{Extension, Multipart, Path, Query, State},
    middleware,
    response::Response,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use utoipa::{
    openapi::security::{ApiKey, ApiKeyValue, SecurityScheme},
    IntoParams, Modify, OpenApi, ToSchema,
};
use uuid::Uuid;

use crate::{
    app::AppState,
    audit::Actor,
    auth::machine::{self, MachineClient, PermitSlot},
    error::ApiResult,
    jobs::{
        events,
        repo::{JobStatus, Owner},
        service::{self, Caller, JobPage, ListParams, Submitted, UploadPermit},
        view::{ErrorView, JobView, ProgressView},
    },
};

fn caller(c: &MachineClient) -> Caller {
    Caller {
        owner: Owner::Client(c.id),
        actor: Actor::Client(c.client_id.clone()),
        source_ip: Some(c.source_ip),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
struct ResultParams {
    /// `txt` (default) or `docx`.
    #[param(example = "txt")]
    format: Option<String>,
}

/// The error body of every non-2xx response. Documentation-only: the real
/// body is built in [`crate::error`].
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ErrorResponse {
    /// Stable, machine-readable code, e.g. `JOB_NOT_FOUND`.
    #[schema(example = "JOB_NOT_FOUND")]
    code: String,
    #[schema(example = "Job not found.")]
    message: String,
    /// Quote this when reporting a problem.
    request_id: String,
    /// Extra context for some codes, e.g. `maxUploadBytes`, or `pages` and `maxPages`.
    #[schema(value_type = Option<Object>)]
    details: Option<serde_json::Value>,
}

/// The multipart request body of `POST /api/v1/jobs`.
#[derive(ToSchema)]
#[allow(dead_code)]
struct UploadForm {
    /// The document: PDF, PNG, JPEG, or TIFF, in exactly one part named `file`.
    #[schema(value_type = String, format = Binary)]
    file: Vec<u8>,
    /// Optional, at most one part. `true` sends the document to the OCR gateway
    /// as handwritten; `false`, or no part at all, as printed text. Exactly the
    /// lowercase text `true` or `false`; anything else is `400 BAD_REQUEST`.
    /// Send it as a form part: a query parameter of this name is ignored.
    #[serde(rename = "isHandWritten")]
    #[schema(inline, required = false, default = "false")]
    is_hand_written: HandWrittenFlag,
}

/// The value of the `isHandWritten` part.
#[derive(ToSchema)]
#[allow(dead_code)]
enum HandWrittenFlag {
    #[serde(rename = "true")]
    True,
    #[serde(rename = "false")]
    False,
}

/// A file download: a string of binary content.
struct BinaryFile;

impl utoipa::PartialSchema for BinaryFile {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, SchemaFormat, SchemaType, Type};
        ObjectBuilder::new()
            .schema_type(SchemaType::Type(Type::String))
            .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary)))
            .into()
    }
}

impl ToSchema for BinaryFile {}

/// Adds the request-signing headers as security schemes. OpenAPI has no
/// native HMAC scheme, so each header is an API key; the operations require
/// all five at once.
struct SignedRequest;

impl Modify for SignedRequest {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        for (name, header, description) in [
            ("ClientId", "X-Client-Id", "Your `oc_…` client ID."),
            ("Timestamp", "X-Timestamp", "Current Unix time in seconds; accepted within 5 minutes of the server clock."),
            ("Nonce", "X-Nonce", "16-64 characters from `A-Z a-z 0-9 _ -`, never reused."),
            ("ContentSha256", "X-Content-SHA256", "Lowercase hex SHA-256 of the raw request body (of the empty string for a GET)."),
            ("Signature", "X-Signature", "Lowercase hex HMAC-SHA256 of the canonical string, keyed with your secret. See the API description."),
        ] {
            let mut value = ApiKeyValue::new(header);
            value.description = Some(description.to_owned());
            components.add_security_scheme(name, SecurityScheme::ApiKey(ApiKey::Header(value)));
        }
    }
}

/// The machine API's OpenAPI document (`docs/openapi.json`).
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Bangla OCR Machine API",
        version = env!("CARGO_PKG_VERSION"),
        description = include_str!("openapi_description.md"),
    ),
    servers((url = "/", description = "Prepend the deployment's path prefix (for example `/intOCR`), if any. The prefix is part of the signed path.")),
    paths(submit, list, read, stream, result),
    components(schemas(
        ErrorResponse, UploadForm, BinaryFile, JobView, ProgressView, ErrorView,
        JobStatus, JobPage, Submitted,
    )),
    modifiers(&SignedRequest),
    tags((name = "jobs", description = "Submit documents and collect their OCR results."))
)]
pub struct ApiDoc;

/// The OpenAPI document as pretty-printed JSON.
pub fn openapi_json() -> Result<String, serde_json::Error> {
    ApiDoc::openapi().to_pretty_json()
}

#[utoipa::path(
    post,
    path = "/api/v1/jobs",
    tag = "jobs",
    summary = "Submit a document",
    description = "Submits one document for OCR. For a handwritten document, add an `isHandWritten` part with the value `true`; the job then reports `isHandWritten: true`. The file is judged by content, not by name, and held only in memory while it uploads. If the upload times out after being sent (`504 GATEWAY_UPLOAD_UNCERTAIN`) it may or may not have been accepted; resubmit deliberately, nothing is retried automatically.",
    request_body(content = UploadForm, content_type = "multipart/form-data"),
    responses(
        (status = 202, description = "Accepted. Poll the job or follow its events.", body = Submitted),
        (status = 400, description = "`BAD_REQUEST`: no `file` part, a second `file` or `isHandWritten` part, a part with any other name, or an `isHandWritten` value other than `true` or `false`.", body = ErrorResponse),
        (status = 401, description = "`UNAUTHORIZED`: authentication failed, for any reason. Check the clock, the secret, and the canonical string, in that order.", body = ErrorResponse),
        (status = 403, description = "`FORBIDDEN`: the caller's address is not in the client's IP allowlist.", body = ErrorResponse),
        (status = 413, description = "`PAYLOAD_TOO_LARGE`: over the upload limit; `details.maxUploadBytes` has it.", body = ErrorResponse),
        (status = 415, description = "`UNSUPPORTED_MEDIA_TYPE`: not a PDF, PNG, JPEG, or TIFF.", body = ErrorResponse),
        (status = 422, description = "`PAGE_LIMIT_EXCEEDED` (`details` has `pages` and `maxPages`), `DOCUMENT_ENCRYPTED`, `DOCUMENT_UNREADABLE`, or `IMAGE_TOO_LARGE`.", body = ErrorResponse),
        (status = 429, description = "`RATE_LIMITED` (over the requests-per-minute limit) or `TOO_MANY_ACTIVE_JOBS`.", body = ErrorResponse, headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
        (status = 502, description = "`GATEWAY_UNAVAILABLE`, `GATEWAY_AUTH_FAILED`, or `GATEWAY_BAD_RESPONSE`. The job is recorded as `failed`.", body = ErrorResponse),
        (status = 503, description = "`BUSY`: the service is at capacity.", body = ErrorResponse, headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
        (status = 504, description = "`GATEWAY_UPLOAD_UNCERTAIN`: the upload timed out after sending.", body = ErrorResponse),
    ),
    security(("ClientId" = [], "Timestamp" = [], "Nonce" = [], "ContentSha256" = [], "Signature" = []))
)]
async fn submit(
    State(state): State<AppState>,
    Extension(client): Extension<MachineClient>,
    Extension(slot): Extension<PermitSlot>,
    multipart: Multipart,
) -> ApiResult<Submitted> {
    let permit = match slot.take() {
        Some(p) => p,
        None => UploadPermit::try_acquire(&state)?,
    };
    service::submit(&state, &caller(&client), permit, multipart).await
}

#[utoipa::path(
    get,
    path = "/api/v1/jobs",
    tag = "jobs",
    summary = "List jobs",
    description = "The caller's jobs, newest first. Pass `nextCursor` back as `cursor` for the next page; it is absent on the last page.",
    params(ListParams),
    responses(
        (status = 200, description = "One page of jobs.", body = JobPage),
        (status = 400, description = "`BAD_REQUEST`: the cursor is malformed.", body = ErrorResponse),
        (status = 401, description = "`UNAUTHORIZED`: authentication failed, for any reason. Check the clock, the secret, and the canonical string, in that order.", body = ErrorResponse),
        (status = 403, description = "`FORBIDDEN`: the caller's address is not in the client's IP allowlist.", body = ErrorResponse),
        (status = 429, description = "`RATE_LIMITED` (over the requests-per-minute limit) or `TOO_MANY_ACTIVE_JOBS`.", body = ErrorResponse, headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
    security(("ClientId" = [], "Timestamp" = [], "Nonce" = [], "ContentSha256" = [], "Signature" = []))
)]
async fn list(
    State(state): State<AppState>,
    Extension(client): Extension<MachineClient>,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<JobPage>> {
    service::list(&state, &caller(&client), &params)
        .await
        .map(Json)
}

#[utoipa::path(
    get,
    path = "/api/v1/jobs/{id}",
    tag = "jobs",
    summary = "Read a job",
    description = "One job: `status`, `pages`, `progress`, `error`, and timestamps. `completed` and `failed` are final. Jobs are deleted 30 days after they finish by default.",
    params(("id" = Uuid, Path, description = "The job ID returned on submit.")),
    responses(
        (status = 200, description = "The job.", body = JobView),
        (status = 401, description = "`UNAUTHORIZED`: authentication failed, for any reason. Check the clock, the secret, and the canonical string, in that order.", body = ErrorResponse),
        (status = 403, description = "`FORBIDDEN`: the caller's address is not in the client's IP allowlist.", body = ErrorResponse),
        (status = 404, description = "`JOB_NOT_FOUND`: no such job for this client (a job owned by someone else looks the same).", body = ErrorResponse),
        (status = 429, description = "`RATE_LIMITED` (over the requests-per-minute limit) or `TOO_MANY_ACTIVE_JOBS`.", body = ErrorResponse, headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
    security(("ClientId" = [], "Timestamp" = [], "Nonce" = [], "ContentSha256" = [], "Signature" = []))
)]
async fn read(
    State(state): State<AppState>,
    Extension(client): Extension<MachineClient>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<JobView>> {
    service::read(&state, &caller(&client), id).await.map(Json)
}

#[utoipa::path(
    get,
    path = "/api/v1/jobs/{id}/result",
    tag = "jobs",
    summary = "Download the OCR result",
    description = "The OCR result of a completed job, as plain text or Word. It can be fetched any number of times, in either format. This service does not store results; they are streamed from the OCR gateway.",
    params(
        ("id" = Uuid, Path, description = "The job ID returned on submit."),
        ResultParams,
    ),
    responses(
        (status = 200, description = "The result file.", content((String = "text/plain"), (BinaryFile = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"))),
        (status = 400, description = "`UNSUPPORTED_FORMAT`: `format` is not `txt` or `docx`.", body = ErrorResponse),
        (status = 401, description = "`UNAUTHORIZED`: authentication failed, for any reason. Check the clock, the secret, and the canonical string, in that order.", body = ErrorResponse),
        (status = 403, description = "`FORBIDDEN`: the caller's address is not in the client's IP allowlist.", body = ErrorResponse),
        (status = 404, description = "`JOB_NOT_FOUND`: no such job for this client (a job owned by someone else looks the same).", body = ErrorResponse),
        (status = 409, description = "`JOB_NOT_COMPLETED`: the job has not completed yet.", body = ErrorResponse),
        (status = 410, description = "`RESULT_UNAVAILABLE`: the OCR gateway no longer holds the result.", body = ErrorResponse),
        (status = 429, description = "`RATE_LIMITED` (over the requests-per-minute limit) or `TOO_MANY_ACTIVE_JOBS`.", body = ErrorResponse, headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
        (status = 502, description = "`GATEWAY_UNAVAILABLE`, `GATEWAY_AUTH_FAILED`, or `GATEWAY_BAD_RESPONSE`.", body = ErrorResponse),
    ),
    security(("ClientId" = [], "Timestamp" = [], "Nonce" = [], "ContentSha256" = [], "Signature" = []))
)]
async fn result(
    State(state): State<AppState>,
    Extension(client): Extension<MachineClient>,
    Path(id): Path<Uuid>,
    Query(params): Query<ResultParams>,
) -> ApiResult<Response> {
    let format = params.format.as_deref().unwrap_or("txt");
    service::download(&state, &caller(&client), id, format).await
}

#[utoipa::path(
    get,
    path = "/api/v1/jobs/{id}/events",
    tag = "jobs",
    summary = "Follow a job (Server-Sent Events)",
    description = "Sends the job's current state, then every change, then closes the stream after `completed` or `failed`. Each event is a `data:` line holding the JSON of a job, the same shape as `GET /api/v1/jobs/{id}`. Comment lines (`: keep-alive`) keep idle connections open. The signature covers this request like any other GET. Polling the job every few seconds is simpler for most integrations.",
    params(("id" = Uuid, Path, description = "The job ID returned on submit.")),
    responses(
        (status = 200, description = "An event stream.", content_type = "text/event-stream", body = JobView),
        (status = 401, description = "`UNAUTHORIZED`: authentication failed, for any reason. Check the clock, the secret, and the canonical string, in that order.", body = ErrorResponse),
        (status = 403, description = "`FORBIDDEN`: the caller's address is not in the client's IP allowlist.", body = ErrorResponse),
        (status = 404, description = "`JOB_NOT_FOUND`: no such job for this client (a job owned by someone else looks the same).", body = ErrorResponse),
        (status = 429, description = "`RATE_LIMITED` (over the requests-per-minute limit) or `TOO_MANY_ACTIVE_JOBS`.", body = ErrorResponse, headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
    security(("ClientId" = [], "Timestamp" = [], "Nonce" = [], "ContentSha256" = [], "Signature" = []))
)]
async fn stream(
    State(state): State<AppState>,
    Extension(client): Extension<MachineClient>,
    Path(id): Path<Uuid>,
) -> ApiResult<impl axum::response::IntoResponse> {
    events::stream(&state, Owner::Client(client.id), id).await
}

/// Routes with a request timeout.
pub fn routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/jobs", post(submit).get(list))
        .route("/api/v1/jobs/{id}", get(read))
        .route("/api/v1/jobs/{id}/result", get(result))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            machine::authenticate,
        ))
}

/// Long-lived routes: no request timeout.
pub fn streaming_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/jobs/{id}/events", get(stream))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            machine::authenticate,
        ))
}
