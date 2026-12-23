# Design

## Context

This is a greenfield project: the directory currently holds only OpenSpec scaffolding. For motivation, see `proposal.md` (Why). For the behavior contract, see `specs/*/spec.md`.

These upstream constraints, taken from the OCR Gateway V3.0 docs, shape the design:

- **Gateway auth.** Each call carries `X-API-KEY`, `X-TIMESTAMP`, and `X-SIGNATURE = hex(HMAC-SHA256(secret, "<ts>:<METHOD>:<path>"))`. The server accepts timestamps within ±120 s. Calls are allowed **only from whitelisted IPs**.
- **Body not signed.** The signature does not cover the body, and there is no nonce. We cannot change this, so the credentials must stay inside one hardened component.
- **SSE needs custom headers.** The status stream requires signed headers. A browser `EventSource` cannot send custom headers, so the browser can never talk to the gateway directly.
- **Two terminal SSE outcomes.** The stream ends with `OCR_SUCCESS` (done) or `QUEUED` (background; progress must then be polled).
- **Download is cheap to repeat.** Download by `traceId` works repeatedly in `txt` or `docx` without reprocessing.
- **Webhook properties.** Webhooks are HTTPS-only to a public address, signed with the **same secret** over `<ts>:<rawBody>`, with a ±300 s window. Delivery is at-least-once and unordered, and must be acknowledged within 10 s.

Conventions in sibling projects under `~/appctl` that we follow: a root `docker-compose.yml`, Postgres 16, and a Next.js frontend in `frontend/` (Next 16.3.x, React 19.2.x, Tailwind 4, TypeScript, pnpm).

Decisions confirmed with the user:
- Two consumer types: backend integrators via an API, and staff via a web UI.
- Status tracking uses SSE plus progress polling, with webhooks opt-in.
- PostgreSQL as the database.
- Accepted inputs: PDF, PNG, JPEG, TIFF.
- Max pages defaults to 20, set from the environment.
- Local accounts for the UI. The user gave no preference here, so this is the default; OIDC is a non-goal for now.

## Goals / Non-Goals

**Goals:**
- One Rust binary is the **only** holder of the gateway credentials and the only component with gateway egress.
- One job engine serves both the machine API and the web API, with identical validation and limits.
- Documents are never stored. Only metadata and status history live in the database.
- The system is safe to run as several backend replicas: job tracking uses leases and status fan-out goes through Postgres.
- Every limit and timeout is configurable by environment variable, and the frontend reads limits at runtime.

**Non-Goals:**
- SSO/OIDC login. The session layer is built so an OIDC provider can be added later without changing job APIs.
- Outbound callbacks or webhooks from **our** service to machine clients. Clients use the SSE stream or polling.
- Storing OCR results, editing OCR text, batch or multi-file submission, email delivery. We never send the gateway's optional email field.
- Per-client page-limit overrides, multi-tenant organizations, HA Postgres, and Kubernetes manifests.
- Sandboxing the PDF parser in a separate process. Listed as a follow-up in Risks.

## Architecture

```
                 clients (intranet / internet)
                          │ HTTPS :443 (HTTP :80 → redirect)
                   ┌──────▼──────┐
                   │    Caddy    │  TLS, HSTS, routing, access log
                   └──┬───────┬──┘
           "/" (UI)   │       │  "/api/*", "/healthz", "/readyz",
                      │       │  "/webhooks/ocr" (backend 404s unless enabled)
              ┌───────▼──┐  ┌─▼────────────────────────┐   signed HTTPS (egress IP whitelisted)
              │ Next.js  │  │ Rust backend (axum)      │──────────────────────► OCR Gateway
              │ standalone│ │  /api/v1  machine (HMAC) │◄────────────────────── webhooks (opt-in)
              │ no secrets│ │  /api/web browser (cookie)│
              └──────────┘  │  job engine + trackers   │
                            └──┬───────────────┬───────┘
                               │ sqlx          │ :9090 /metrics (internal network only)
                          ┌────▼─────┐
                          │ Postgres │  (internal network only)
                          └──────────┘
```

The browser calls the backend directly at the same origin. Caddy routes `/api/*` to it, so cookies are first-party and no CORS is needed. The Next.js server holds no auth logic and no secrets. Its middleware only redirects when the session cookie is absent (a UX nicety), and the backend enforces all authorization.

## Decisions

### D1. The Rust backend is the sole gateway client (gateway/BFF pattern)
We cannot hand the gateway secret to integrators or browsers. The IP whitelist needs one static egress point. SSE needs signed headers. Centralizing gateway access also lets us enforce our own page and size limits, ownership, and audit before any gateway quota is spent.
*Alternatives:* Next.js route handlers calling the gateway (rejected: puts secrets in the frontend tier, gives two runtimes to harden, and the user asked for Rust). Giving integrators their own gateway keys (rejected: no central limits or audit, and IP-whitelist churn).

### D2. Backend stack
- `axum` 0.8, `tokio`, and `tower-http` for trace, request-id, body limit, timeout, and concurrency limit.
- `reqwest` with `rustls` (no OpenSSL), `redirect::Policy::none()`, and `eventsource-stream` for SSE parsing.
- `sqlx` (Postgres, compile-checked queries, offline mode for CI and Docker builds) with versioned migrations.
- Crypto: `hmac`, `sha2`, `subtle`, `argon2`, `aes-gcm`, `rand` (OsRng), `secrecy` + `zeroize`.
- Document inspection: `infer` for magic bytes, `lopdf` for PDF pages and encryption, `tiff` for frame count, `imagesize` for header-only dimensions.
- Telemetry: `tracing` + `tracing-subscriber` (JSON), `metrics` + `metrics-exporter-prometheus`.
- Rate limits: `governor`. CLI subcommands: `clap`. IDs: `uuid` v7. Errors: `thiserror` / `anyhow`.

*Alternatives:* actix-web (capable, but axum's tower middleware fits the hardening layers better). Diesel or SeaORM (sqlx's async-first, SQL-visible queries are easier to audit).

Module layout (one crate, `backend/`): `config`, `error`, `http` (router, extractors, middleware), `gateway` (signing, client, SSE, mapping), `jobs` (service, validation, tracker, fan-out, retention), `auth/{machine,session,csrf,password}`, `webhooks` (receiver, processor, delivery monitor), `admin`, `audit`, `ops` (health, metrics), `cli` (migrate, create-admin, check-gateway).

### D3. Two route groups, one `Principal`, one job service
- `/api/v1/*` accepts only the machine-signature extractor.
- `/api/web/*` accepts only the session extractor, plus the CSRF layer on unsafe methods.

Both produce `Principal::{User{id, role}, Client{id}}`. The job service takes a `Principal` and applies ownership with SQL `WHERE owner = $principal`. Splitting the auth schemes by path keeps one auth type from being smuggled into the other route group (no "either works" endpoints).

Endpoints:

| Group | Method & path | Notes |
|---|---|---|
| machine | `POST /api/v1/jobs` | multipart, exactly one part named `file` → 202 |
| machine | `GET /api/v1/jobs` · `GET /api/v1/jobs/{id}` | cursor pagination (`limit` ≤ 100) |
| machine | `GET /api/v1/jobs/{id}/events` | SSE |
| machine | `GET /api/v1/jobs/{id}/result?format=txt\|docx` | streamed passthrough |
| web | `GET /api/web/config` | public: `maxPages`, `maxUploadBytes`, `acceptedTypes` |
| web | `POST /api/web/auth/login` · `POST /api/web/auth/logout` · `GET /api/web/session` | session returns user + CSRF token |
| web | `POST /api/web/me/password` | |
| web | `/api/web/jobs…` | same shape as the machine job endpoints |
| web (admin) | `/api/web/admin/users…`, `/clients…` (create, patch, rotate, revoke), `/jobs`, `/webhook-deliveries`, `/audit` | |
| ops | `GET /healthz`, `GET /readyz` | `:9090/metrics` on a separate listener |
| gateway | `POST /webhooks/ocr` | mounted only when `OCR_WEBHOOK_ENABLED=true` |

### D4. Machine-client auth: HMAC signed requests (canonical v1)
Headers: `X-Client-Id`, `X-Timestamp`, `X-Nonce` (16–64 chars `[A-Za-z0-9_-]`), `X-Content-SHA256`, `X-Signature`.

Canonical string: `v1\n{ts}\n{nonce}\n{METHOD}\n{path}\n{query}\n{sha256(body)}`.
- `query`: parameters sorted by key then value, RFC 3986-encoded, joined with `&`. Empty if there are none.
- Body hash for GET is the SHA-256 of the empty string.

Verification order: header shape → timestamp window (±300 s) → client exists and is active → body hash → HMAC (constant-time, `Mac::verify_slice`) against the active secret, then the grace-period secret → IP allowlist (403 `FORBIDDEN`, only for an authenticated caller, so unauthenticated callers cannot probe allowlists) → nonce insert → per-client rate limit (429). The nonce goes into `client_nonces(client_id, nonce)` with a unique key and `ON CONFLICT` treated as a replay. Every failure returns the same 401. The specific reason goes to logs and a labeled metric (`reason` from a fixed enum).

Why HMAC rather than a bearer API key: tamper evidence for body and query, real replay protection, and protection even if a TLS-terminating hop logs headers. Integrators already implement the gateway's very similar scheme. The cost is that the server must keep a **recoverable** secret. Secrets are therefore encrypted with AES-256-GCM under `APP_MASTER_KEY` (32 random bytes, base64), with a random 96-bit nonce per row and a `key_version` column for future master-key rotation.

*Alternatives:* bearer keys hashed at rest (simpler, but no replay or tamper protection). mTLS (strong, but heavy certificate operations for integrators; Caddy can add it later). OAuth2 client credentials (needs an authorization server).

Uploads: the multipart body is read fully, under the size limit, to hash it. That buffer is needed anyway for page counting. Memory is bounded by `OCR_MAX_CONCURRENT_UPLOADS × OCR_MAX_UPLOAD_BYTES`, enforced by a semaphore. When the semaphore is saturated, the request gets 503 `BUSY` with `Retry-After`.

`docs/machine-api.md` will ship a signing walkthrough, a fixed test vector, and curl/openssl, Python, and Node examples.

### D5. Web auth: opaque server-side sessions, Argon2id, synchronizer CSRF
- **Session token.** 32 random bytes in base64url, sent in the cookie `__Host-ocr_session` (`HttpOnly; Secure; SameSite=Strict; Path=/`). The database stores `SHA-256(token)`. A fresh token is issued at every login, so session fixation is impossible. Idle timeout is 30 min and absolute lifetime is 12 h, both configurable. `last_seen_at` is updated at most once per minute to limit writes.
- **CSRF.** A random per-session token is stored with the session and returned by `GET /api/web/session`. The frontend sends it as `X-CSRF-Token` on unsafe methods. The backend also requires `Origin` to equal `PUBLIC_ORIGIN`, or `Sec-Fetch-Site: same-origin` when `Origin` is absent.
- **Passwords.** Argon2id with OWASP baseline parameters (m=19 MiB, t=2, p=1), configurable. Unknown usernames are verified against a precomputed dummy hash to even out timing. A small embedded common-password list (top 10k) is used for rejection.
- **Brute force.** A per-IP token bucket lives in memory. A per-username failure counter with exponential `locked_until` lives in the database, so it holds across replicas.

*Alternatives:* JWTs (rejected: revocation on disable or password change is the requirement, and stateless tokens make that hard). Cookie-signed sessions without DB state (rejected for the same reason).

### D6. Frontend: Next.js App Router, same-origin, runtime config
- Next 16.3.x, React 19.2.x, TypeScript strict, Tailwind 4, pnpm, `output: 'standalone'`, matching the sibling projects.
- Pages: `/login`, `/` (upload), `/jobs`, `/jobs/[id]`, `/admin/users`, `/admin/clients`, `/admin/webhooks`, `/admin/audit`.
- A typed `lib/api.ts` wrapper adds `X-CSRF-Token`, maps error `code`s to Bangla and English messages, and redirects on 401.
- Progress uses `EventSource('/api/web/jobs/{id}/events')`. That is same-origin, so cookies are sent. On error it backs off and retries, then falls back to polling `GET /jobs/{id}`.
- The result preview fetches the `txt` result and renders it in a `<pre>` as a text node. `dangerouslySetInnerHTML` is banned via an ESLint rule.
- CSP uses a per-request nonce set in `middleware.ts`: `default-src 'self'; script-src 'self' 'nonce-…' 'strict-dynamic'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`. The `'unsafe-inline'` for styles is a Tailwind/Next trade-off, noted in Risks.
- The Noto Sans Bengali font is self-hosted through `next/font/local`, so there are no third-party requests at runtime.
- The return-to parameter on login is accepted only if it starts with a single `/` and not `//`.

### D7. Job engine, tracking, and fan-out
- **Submit, inline.** Authenticate → acquire the upload semaphore → validate (D9) → check the active-job cap → `INSERT job (submitting)` → gateway upload (timeout 120 s) → store `traceId` and `projectId`, set `processing` → wake the tracker → return 202. The document buffer is dropped when the handler returns.
  - Doing the upload inline (instead of queueing) avoids ever writing documents to disk or the database, and gives the caller an immediate gateway error.
  - An upload timeout after the body was sent becomes `GATEWAY_UPLOAD_UNCERTAIN`. It is not retried, because an unsigned-body replay could cause double processing upstream.
- **Tracker leasing.** Columns `jobs.lease_owner` and `lease_expires_at` (60 s, renewed every 20 s). An instance claims work with `UPDATE … WHERE id IN (SELECT id FROM jobs WHERE status IN ('processing','queued') AND (lease_expires_at IS NULL OR lease_expires_at < now()) FOR UPDATE SKIP LOCKED LIMIT n) RETURNING …`. A sweeper runs every 15 s, which also covers restart recovery.
- **Tracking strategy.** A fresh job first opens the gateway SSE stream, with an idle-read timeout of 90 s. On `QUEUED`, a stream drop, or a recovered job, it switches to progress polling every `OCR_PROGRESS_POLL_INTERVAL_SECS` (10 s ±20 % jitter) until terminal or `OCR_MAX_TRACKING_SECS` (default 3 h) → `GATEWAY_TIMEOUT`.
- **Status mapping.** The raw upstream value is always kept in `job_events.upstream_status`.

  | Upstream | Ours |
  |---|---|
  | `OCR_SUCCESS` | `completed` |
  | `QUEUED`, `OCR_QUEUED` | `queued` |
  | `*_FAILED`, `FAILED`, `ERROR`, `OCR_FAILURE` | `failed` (`GATEWAY_OCR_FAILED`) |
  | anything else (`PDF_PROCESSING`, `OCR_PROCESSING`, …) | `processing` |

  Unknown values are logged once per value, at warn level.
- **Guarded transitions.** Every update is `UPDATE jobs SET … WHERE id=$1 AND status NOT IN ('completed','failed') AND (last_event_at IS NULL OR last_event_at <= $occurred_at)`. SSE, polling, and webhooks can race safely, and terminal states stay final.
- **Fan-out to our SSE clients.** After each committed update, `SELECT pg_notify('job_updates', job_id::text)`. Each instance holds one `PgListener` and forwards to an in-process `tokio::sync::broadcast`. The per-job SSE handler re-reads the row on notification, so the notify payload carries only the ID and no data. The handler also sends `: keep-alive` every 15 s, closes after a terminal state, and re-reads on lag.

### D8. Results are never stored; download is a streamed passthrough
`GET …/result?format=` checks ownership and `completed`, then streams the gateway body through. We set our own headers:
- `Content-Type`: `text/plain; charset=utf-8` or `application/vnd.openxmlformats-officedocument.wordprocessingml.document`
- `Content-Disposition: attachment; filename*=UTF-8''<sanitized-stem>.<ext>`
- `Cache-Control: no-store`
- `X-Content-Type-Options: nosniff`

Gateway headers are never forwarded. A gateway 404 or 410 maps to our 410 `RESULT_UNAVAILABLE`, for the case where upstream retention expired.
*Alternative:* caching results in the database or object storage (rejected for now: it widens what is kept about document contents. It can be added behind a flag if gateway retention proves short).

### D9. Document validation (untrusted input)
- **Multipart.** Exactly one file part named `file`. Any other part → 400. The body limit is applied at the layer level before buffering.
- **Filename.** Sanitized: basename only, control and bidi characters stripped, at most 200 chars. It is used only for display and for the `Content-Disposition` stem, never as a filesystem path.
- **Type.** Determined by `infer` magic bytes, with an allowlist {pdf, png, jpeg, tiff}.
- **Page counting** runs in `spawn_blocking` under a 10 s timeout:
  - PDF: `lopdf::Document::load_mem`, which opens an encrypted PDF with the empty user password when it can. If a password is still needed (`/Encrypt` remains in the trailer) → `DOCUMENT_ENCRYPTED`. A PDF that opens without a password (owner password or permission flags only, e.g. printing blocked) is accepted and counted like any other. Count with `get_pages().len()`. A parse error → `DOCUMENT_UNREADABLE`.
  - TIFF: iterate IFDs, stopping at `max_pages + 1`.
  - PNG/JPEG: one page. Header-only dimensions are checked against `OCR_MAX_IMAGE_PIXELS` (default 60 MP, enough for A4 at 600 dpi ≈ 35 MP).
- **Limit check.** `pages > OCR_MAX_PAGES` → 422 `PAGE_LIMIT_EXCEEDED {pages, maxPages}`.

### D10. Gateway client specifics
- **Base URL and egress.** `OCR_GATEWAY_BASE_URL` must be `https://`, unless `OCR_GATEWAY_ALLOW_INSECURE=true` permits `http://` (the e2e fake gateway, or an internal gateway host on a trusted network; traffic is then unencrypted). Redirects are disabled. There are separate `reqwest` clients for unary calls (connect 10 s, total 60 s, upload 120 s) and for SSE (connect 10 s, no total timeout, idle-read timeout in our loop).
- **Signing.** The signed path is the path relative to the base URL. `OCR_GATEWAY_SIGN_BASE_PATH=true` prepends the base path (`/dev`).
- **Proxy Basic auth (added 2026-11-15).** Built because the internal gateway host (`http://172.22.11.242/dev`) answers `401` with `WWW-Authenticate: Basic`, which looked like nginx `auth_basic`. **Corrected later that day:** that 401 comes from the gateway application (Spring Security's default challenge, `realm="Realm"`), so it is a rejected API key, not a proxy password; OCR API doc V3.0 uses no Basic auth. The option stays, off by default, for a real proxy. Optional `OCR_GATEWAY_BASIC_AUTH`(`_FILE`) = `username:password` adds `Authorization: Basic` to every request, precomputed once and marked sensitive. The signature scheme uses only `X-*` headers, so the two do not collide.
- **Field names and query parameters.** The upload field name (`OCR_GATEWAY_UPLOAD_FILE_FIELD`, default `file`) and download format parameter (`OCR_GATEWAY_DOWNLOAD_FORMAT_PARAM`, default `outputFileType`) are configurable. Per OCR API doc V3.0, status stream, progress and download all carry the upload's `projectId`, and downloads carry `layoutAlgorithm` (`OCR_GATEWAY_LAYOUT_ALGORITHM`, `1` or `2`, default `1`). None of these are signed (the query is excluded).
- **Retries.** Only idempotent GETs are retried: 3 attempts, exponential backoff 0.5 s → 4 s with full jitter, re-signed each time. Gateway 401/403 → `GATEWAY_AUTH_FAILED`, never retried, `gateway_auth_failures_total` incremented, error log suggesting clock/IP/key checks.
- **Connectivity check.** `ocr-backend check-gateway` makes one signed read-only call (the webhook delivery listing) and prints only `OK` or a classified failure (`AUTH`, `NETWORK`, `TLS`, `HTTP <code>`). The operator can verify credentials, IP whitelist, clock skew, and the `/dev` signing question **without anyone seeing the secret**.

### D11. Webhook receiver (opt-in)
- **Route.** `POST /webhooks/ocr` is mounted only when `OCR_WEBHOOK_ENABLED=true`; otherwise the router's 404 applies.
- **Request checks.** `Content-Type: application/json`, body ≤ 64 KiB, extracted as raw `Bytes`.
- **Verification.** Timestamp ±300 s → HMAC over `ts + ":" + raw` with the gateway secret → `verify_slice` constant-time.
- **Storage and ack.** `INSERT INTO webhook_events(event_id PK, type, occurred_at, payload jsonb, received_at) ON CONFLICT DO NOTHING`, then 200. Duplicates are acknowledged too.
- **Processing.** A background processor, triggered by `pg_notify` plus a 30 s sweep, applies events through the same guarded transition as D7, with `occurred_at` as the ordering key. Unmatched traces get `outcome='unmatched'`.
- **Delivery monitor.** Every 5 min, `GET /api/notifications/webhooks?page=0&size=20` (signed; the query is excluded from the signature). It updates gauges `webhook_deliveries{status=…}`, logs a warning per newly seen `EXHAUSTED` `eventId`, and caches the last listing for the admin view.

### D12. Configuration and secrets
- **Loading.** One `Config` struct is loaded at startup. Each secret field accepts `NAME` or `NAME_FILE` (setting both is an error), and is wrapped in `SecretString` / `SecretBox<[u8;32]>`. Validation failures name the variable, never the value.
- **Required secrets:** `OCR_GATEWAY_API_KEY`, `OCR_GATEWAY_API_SECRET`, `APP_MASTER_KEY`, and `DATABASE_URL` (contains the DB password).
- **No session-signing key** is needed: sessions are opaque random tokens.
- **Provisioning (operator-only).**
  - `cp .env.example .env && chmod 600 .env`, then edit locally, or put files under `./secrets/` mounted as Docker secrets.
  - Generate the master key with `openssl rand -base64 32`.
  - The implementing agent creates only `.env.example` and must never ask for, read, echo, or commit real values.
  - Credentials are validated with `check-gateway` (D10).

| Variable | Default | Purpose |
|---|---|---|
| `PUBLIC_ORIGIN` | — (required) | Exact origin for CSRF Origin check, e.g. `https://ocr.example.gov.bd` |
| `BIND_ADDR` / `METRICS_BIND_ADDR` | `0.0.0.0:8080` / `0.0.0.0:9090` | Listeners |
| `TRUSTED_PROXIES` | `` (none) | CIDRs whose `X-Forwarded-For` is honored (set to the compose edge network) |
| `DATABASE_URL`(`_FILE`) | — (required) | Postgres DSN |
| `DB_AUTO_MIGRATE` | `false` | Apply migrations on start |
| `DATABASE_PASSWORD`(`_FILE`) / `DATABASE_MAX_CONNECTIONS` | — / `20` | Optional password injected into `DATABASE_URL`; pool size |
| `OCR_GATEWAY_BASE_URL` | `https://ocr.bangla.gov.bd/dev` | Gateway base |
| `OCR_GATEWAY_API_KEY`(`_FILE`), `OCR_GATEWAY_API_SECRET`(`_FILE`) | — (required) | Gateway credentials |
| `OCR_GATEWAY_SIGN_BASE_PATH` | `false` | Include `/dev` in the signed path |
| `OCR_GATEWAY_BASIC_AUTH`(`_FILE`) | unset (off) | `username:password` for a proxy in front of the gateway |
| `OCR_GATEWAY_ALLOW_INSECURE` | `false` | Permit an `http://` gateway base URL |
| `OCR_GATEWAY_UPLOAD_FILE_FIELD` / `OCR_GATEWAY_DOWNLOAD_FORMAT_PARAM` | `file` / `outputFileType` | Upstream field names (doc V3.0) |
| `OCR_GATEWAY_LAYOUT_ALGORITHM` | `1` | `layoutAlgorithm` sent on downloads; `1` or `2` only |
| `OCR_GATEWAY_*_TIMEOUT_SECS` | 10 / 60 / 120 | connect / request / upload |
| `OCR_GATEWAY_SSE_IDLE_TIMEOUT_SECS` | `90` | Idle-read timeout on the gateway SSE stream |
| `OCR_MAX_PAGES` | `20` | Max pages per document |
| `OCR_MAX_UPLOAD_BYTES` | `26214400` | Max upload size |
| `OCR_MAX_IMAGE_PIXELS` | `60000000` | Decompression-bomb guard |
| `OCR_MAX_ACTIVE_JOBS_PER_PRINCIPAL` | `5` | Concurrency cap per owner |
| `OCR_MAX_CONCURRENT_UPLOADS` | `4` | Memory bound for buffered uploads |
| `OCR_PROGRESS_POLL_INTERVAL_SECS` / `OCR_MAX_TRACKING_SECS` | `10` / `10800` | Tracking |
| `JOB_RETENTION_DAYS` / `AUDIT_RETENTION_DAYS` | `30` / `365` | Retention |
| `APP_MASTER_KEY`(`_FILE`) | — (required) | 32-byte base64, encrypts client secrets |
| `SESSION_IDLE_TIMEOUT_MINS` / `SESSION_ABSOLUTE_TIMEOUT_HOURS` | `30` / `12` | Sessions |
| `LOGIN_MAX_FAILURES` | `5` | Before backoff |
| `MACHINE_SIG_WINDOW_SECS` / `MACHINE_SECRET_ROTATION_GRACE_HOURS` / `MACHINE_DEFAULT_RATE_LIMIT_PER_MIN` | `300` / `24` / `60` | Machine auth |
| `OCR_WEBHOOK_ENABLED` / `OCR_WEBHOOK_MAX_BODY_BYTES` / `OCR_WEBHOOK_TOLERANCE_SECS` / `OCR_WEBHOOK_DELIVERY_POLL_SECS` | `false` / `65536` / `300` / `300` | Webhooks |
| `LOG_LEVEL` | `info` | tracing filter |
| `HTTP_REQUEST_TIMEOUT_SECS` / `HTTP_MAX_CONCURRENT_REQUESTS` | `180` / `1024` | Non-streaming request timeout (must exceed the upload timeout); concurrency cap → 503 `BUSY` |

### D13. Data model (Postgres, sqlx migrations)
- `users`: `id uuid`, `username citext unique`, `password_hash`, `role` (`admin|user`), `is_active`, `failed_logins`, `locked_until`, `password_changed_at`, timestamps.
- `sessions`: `id`, `token_hash bytea unique`, `user_id → users ON DELETE CASCADE`, `csrf_token`, `created_at`, `last_seen_at`, `expires_at`, `ip inet`, `user_agent` (truncated).
- `machine_clients`: `id`, `client_id text unique` (public, `oc_` + 16 random chars), `name`, `is_active`, `ip_allowlist cidr[]`, `rate_limit_per_min`, `created_by`, `created_at`, `revoked_at`.
- `machine_client_secrets`: `id`, `client_fk`, `ciphertext`, `nonce`, `key_version`, `created_at`, `valid_until` (null = current), `revoked_at`.
- `client_nonces`: `(client_fk, nonce)` PK, `expires_at`, swept every minute.
- `jobs`: `id uuid v7`, `owner_user_id` / `owner_client_id` (exactly one set: CHECK), `filename`, `media_type`, `size_bytes`, `page_count`, `status`, `upstream_trace_id unique`, `upstream_project_id`, `upstream_status`, `progress jsonb`, `error_code`, `error_message`, `last_event_at`, `lease_owner`, `lease_expires_at`, `created_at`, `updated_at`, `finished_at`. Indexes on `(owner_*, created_at desc)` and partial `(status) WHERE status IN ('processing','queued')`.
- `job_events`: `bigserial`, `job_id → jobs ON DELETE CASCADE`, `source` (`sse|progress|webhook|system`), `upstream_status`, `status`, `progress`, `occurred_at`, `recorded_at`.
- `webhook_events`: `event_id PK`, `type`, `occurred_at`, `payload jsonb`, `received_at`, `processed_at`, `outcome`.
- `audit_log`: `bigserial`, `at`, `actor_kind`, `actor_id`, `action`, `target_kind`, `target_id`, `source_ip`, `outcome`, `details jsonb`. Append-only: the app DB role gets `INSERT, SELECT` only, and purging happens through a `SECURITY DEFINER` function `purge_audit_before(timestamptz)` owned by the migration role.

Two DB roles: `ocr_migrator` (owner, used by `migrate`) and `ocr_app` (least privilege, used at runtime).

### D14. Rate limiting placement
Per-machine-client and per-login-IP limits are in-process `governor` buckets, so with N replicas the effective ceiling is N×. That is acceptable for an internal service and documented. Correctness-critical limits use the database and hold globally: the active-job cap, username lockout, and nonce uniqueness. Caddy adds a coarse global per-IP limit at the edge.

### D15. Deployment
- **Root `docker-compose.yml`.** Services: `caddy` (only one publishing `80/443`), `frontend`, `backend`, `db` (postgres:16, volume, no published port), and a one-shot `migrate` (same backend image, `ocr-backend migrate`, `ocr_migrator` creds).
- **Networks.** `edge` (caddy ↔ frontend/backend) and `data` (backend ↔ db, `internal: true`). The backend also needs default egress to reach the gateway from the whitelisted IP.
- **Backend image.** Multi-stage `rust:1-bookworm` → `gcr.io/distroless/cc-debian12:nonroot`, built with `SQLX_OFFLINE=true`.
- **Frontend image.** `node:22-alpine` standalone runtime as user `node`.
- **Hardening for all app services.** `read_only: true` (+ `tmpfs: /tmp`), `cap_drop: [ALL]`, `security_opt: [no-new-privileges:true]`, healthchecks.
- **Caddy.** `deploy/Caddyfile`: automatic HTTPS (ACME) or an operator-provided cert or internal CA, HSTS, `-Server` header, route matchers as in the architecture diagram. `/metrics` is never routed.
- **Version control and CI.** `.gitignore` / `.dockerignore` exclude `.env`, `secrets/`, `target/`, `node_modules/`, `.next/`. The project dir is not yet a git repo; initializing one is left to the operator. CI-ready scripts: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, `cargo deny check` (advisories + licenses), `pnpm lint`, `pnpm typecheck`, `pnpm test`, `pnpm audit --prod`.

### D16. Testing strategy
- **Unit.** Gateway signing against the documented vector (`1704470400:POST:/api/ocr/upload`). Machine canonical-string vectors. Webhook signature over raw bytes, including the re-serialization negative case. Status mapping. Page counting on fixture files (1/20/21-page PDF, password-to-open PDF, permission-restricted PDF, corrupt PDF, 3-frame TIFF, pixel-bomb PNG, disguised file). Config validation (`OCR_MAX_PAGES` = unset, 5, 0, abc).
- **Integration.** Run with `sqlx::test` against a Postgres container and an in-process **fake gateway** (axum) that verifies our signatures and can script SSE sequences (`OCR_SUCCESS` path, `QUEUED` path, drop mid-stream), progress responses, 401s, slow uploads, and download bodies. This covers job lifecycle, ownership 404s, guarded transitions under racing sources, lease takeover after a simulated crash, replay rejection, rotation grace, IP allowlist with trusted/untrusted proxies, CSRF, session expiry, and webhook dedupe and out-of-order events.
- **Frontend.** Vitest + Testing Library for the API wrapper and error mapping. Playwright smoke against the compose stack with the fake gateway: login → upload → progress → preview → download both formats; admin creates client and sees the secret once.

## Risks / Trade-offs

- **[Missing upstream doc tables]** (upload fields, download parameter, SSE/progress parameters, webhook events and headers) → Field names are configurable. The fake gateway encodes our assumptions in one place. `check-gateway` plus one supervised dev upload confirm them before go-live.
- **[`/dev` signed-path ambiguity]** → The `OCR_GATEWAY_SIGN_BASE_PATH` switch. `check-gateway` reports `AUTH` failure distinctly, so the operator can flip it and retry.
- **[Gateway 120 s clock window]** → Hosts must run NTP (documented). Gateway 401s are counted and logged with a clock-skew hint. Each retry re-signs.
- **[IP whitelist]** → The backend needs a stable egress IP (NAT or static), documented in the operations guide. A whitelist failure shows up as `GATEWAY_AUTH_FAILED`.
- **[Parsing untrusted PDFs/TIFFs in-process]** → Size cap, blocking pool with timeout, magic-byte allowlist, `cargo deny` advisories, fixture and fuzz-style tests. Follow-up: move inspection into a sandboxed subprocess (seccomp, no network) if the threat model requires it.
- **[Inline upload holds request slots]** → Upload semaphore, 120 s timeout, 503 `BUSY` with `Retry-After`. The memory ceiling is configurable.
- **[Upload timeout ambiguity]** → `GATEWAY_UPLOAD_UNCERTAIN` rather than a retry, to avoid duplicate upstream jobs. The user resubmits deliberately.
- **[Results not cached; gateway retention unknown]** → 410 `RESULT_UNAVAILABLE` with a clear message. A caching flag can come later if needed.
- **[Webhook and API signing share the gateway secret]** (upstream design) → One secret store and one rotation procedure. The webhook stays off unless needed, which keeps the public surface minimal.
- **[`APP_MASTER_KEY` loss or compromise]** → Loss makes machine secrets unverifiable, so every client must be rotated (documented runbook). Back up the key in the secret manager. `key_version` allows re-encryption under a new key.
- **[In-memory rate limits per replica]** → Documented N× ceiling. Global correctness limits live in the database. Edge limits in Caddy.
- **[CSP `style-src 'unsafe-inline'`]** → Needed by the Next/Tailwind runtime. Scripts stay nonce-locked, and OCR output is rendered as text only.

## Migration Plan

Greenfield, so there is no data migration. Rollout:

1. The operator provisions secrets locally (`.env` with mode 0600, or `./secrets/*`). Nothing is shared through chat or committed.
2. `docker compose run --rm migrate` creates the schema and DB roles.
3. `docker compose run --rm backend ocr-backend create-admin --username <name>` prompts for the password on the TTY.
4. `docker compose run --rm backend ocr-backend check-gateway` must print `OK`. If it reports `AUTH`, check the clock, the IP whitelist, and `OCR_GATEWAY_SIGN_BASE_PATH`.
5. `docker compose up -d`, then a smoke test: log in, upload a 1-page image and a 21-page PDF (expect rejection), download txt and docx.
6. Optional: enable webhooks. Register `https://<public-host>/webhooks/ocr` with the gateway admin, set `OCR_WEBHOOK_ENABLED=true`, and restart.

**Rollback:** redeploy the previous image tags. Migrations are forward-only, so take a `pg_dump` before each migration and restore it if a schema rollback is needed. Disabling webhooks is a config flip.

## Open Questions

These are deferrable: each has a configurable default and does not change the specs, approach, or tasks.

1. Upload `multipart/form-data` field names and any optional fields. The table is missing from the docs. Default: a single `file` field. We will not send `email`. **Answered by real traffic (2026-12-23):** `file` is accepted for PDF, PNG and JPEG; every TIFF upload so far (73, one client, 2026-12-15) got HTTP 400.
2. Download query parameter name and values. **Answered by OCR API doc V3.0 (2026-11-15):** `projectId` (required), `outputFileType=txt|docx` (required), `layoutAlgorithm=1|2` (required), `isNewsPaper` (optional, not sent). The doc does not say what layout 1 and 2 mean; default `1`.
3. Whether the SSE status and progress endpoints take any parameters besides `{traceId}`. **Answered by doc V3.0:** both require `projectId`; SSE also takes optional `isHandWritten` and `email` (not sent).
4. Whether the signed `REQUEST_URI` includes the `/dev` base path. Default: no, behind a switch. **Answered (2026-12-23):** no; `check-gateway` prints `OK` with `OCR_GATEWAY_SIGN_BASE_PATH=false`.
5. Webhook "Events" and "Headers" tables: the full event-type list, the payload field that carries the trace ID, and the exact header names. Assumed: `X-Timestamp`, `X-Signature`, `X-Event-Id`, and the trace ID at `payload.traceId`, falling back to `payload.taskId`.
6. The gateway's failure status values, to complete the mapping in D7. Still open on 2026-12-23: no failure status seen in real traffic.
7. Production gateway base URL (only `/dev` is documented), and whether the gateway enforces its own page limit.
8. TLS certificate source for the public host: ACME vs. a government or internal CA.
