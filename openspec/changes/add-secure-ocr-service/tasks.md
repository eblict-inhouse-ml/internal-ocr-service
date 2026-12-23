# Tasks

> **Secrets rule for implementers:** never ask for, read, print, or commit real credential values, including the gateway API key and secret, `APP_MASTER_KEY`, and DB passwords. Create only `.env.example` with placeholders. The operator provisions real values locally (design D12) and verifies them with `ocr-backend check-gateway`.

## 1. Repository scaffolding

- [x] 1.1 Create the top-level layout `backend/`, `frontend/`, `deploy/`, `docs/`, `secrets/` (git-ignored, with `.gitkeep`). Verify with `ls` that all exist.
- [x] 1.2 Add root `.gitignore` and `.dockerignore`. Both must exclude `.env`, `.env.*` (except `.env.example`), `secrets/*` (except `.gitkeep`), `backend/target/`, `frontend/node_modules/`, and `frontend/.next/`. Verify with `git check-ignore -v .env secrets/x` after a scratch `git init`, or by inspecting the patterns.
- [x] 1.3 Add a root `.env.example` listing every variable from design D12, with safe defaults and `CHANGE_ME` placeholders for secrets, plus a comment block on `chmod 600 .env`, `*_FILE` usage, and `openssl rand -base64 32`. Verify no value looks like a real key (only placeholders).
- [x] 1.4 Initialize the Rust crate `backend/` (binary `ocr-backend`, edition 2021, pinned `rust-toolchain.toml`). Add D2 dependencies with `rustls`-only TLS features. Verify `cargo build` succeeds.
- [x] 1.5 Initialize `frontend/` with Next 16.3.x, React 19.2.x, TypeScript strict, Tailwind 4, ESLint, pnpm, and `output: 'standalone'`, matching sibling projects. Verify `pnpm build` succeeds.

## 2. Quality and security gates

- [x] 2.1 Add `backend/deny.toml` (advisories deny, license allowlist, ban `openssl-sys`) and `clippy.toml`. Verify `cargo deny check` and `cargo clippy -- -D warnings` pass on the skeleton.
- [x] 2.2 Add a root `Makefile` (or `justfile`) with a `check` target. It runs `cargo fmt --check`, clippy, `cargo test`, `cargo deny check`, `pnpm lint`, `pnpm typecheck`, `pnpm test`, and `pnpm audit --prod`. Verify `make check` passes on the skeleton.
- [x] 2.3 Add `scripts/scan-bundle-for-secrets.sh`. It greps `frontend/.next` for configured secret env values (read from the environment at run time, never printed) and for `OCR_GATEWAY_` strings. Verify it exits 0 on a clean build and non-zero on a planted dummy string.

## 3. Backend foundation: config, errors, HTTP skeleton, ops

- [x] 3.1 Implement `config` with the D12 variables, `NAME`/`NAME_FILE` secret loading (both set is an error, trailing newline trimmed), `SecretString` wrapping, and validation errors that name the variable without its value. Unit-test: `OCR_MAX_PAGES` unset→20, `5`→5, `0`/`abc`→startup error naming it; `_FILE` loading; Debug output shows redaction; non-https gateway URL rejected.
- [x] 3.2 Implement the uniform `ApiError` with stable `code`, `message`, `requestId` JSON, and generic 500s. Unit-test that a sqlx error maps to `INTERNAL_ERROR` with no SQL text in the body.
- [x] 3.3 Build the axum router skeleton:
  - layers: request-id (UUID v7, echoed as `X-Request-Id`), JSON `tracing` with header redaction (`X-API-KEY`, `X-SIGNATURE`, `X-Signature`, `Cookie`, `Set-Cookie`, `X-CSRF-Token`), global body limit, request timeout (excluding SSE routes), and concurrency limit
  - generic 404 and 405 bodies with no framework fingerprint

  Integration-test the header echo, the redaction (capture logs), and 404 body shape.
- [x] 3.4 Implement `/healthz` (always 200 `{"status":"ok"}`) and `/readyz` (503 when the DB ping fails). Implement the Prometheus exporter on `METRICS_BIND_ADDR`, separate from the API listener, with request count and latency metrics by route template and status. Test readiness with the DB stopped, and confirm `/metrics` is absent from the API listener.

## 4. Database schema and migrations

- [x] 4.1 Write sqlx migrations for all D13 tables, indexes, CHECK constraints (job owner exactly one), and `citext`. Verify `sqlx migrate run` succeeds on a fresh Postgres 16.
- [x] 4.2 Add a migration that creates the `ocr_app` role with least privilege: `INSERT, SELECT` on `audit_log`; no `UPDATE`/`DELETE` there. Add the `SECURITY DEFINER` `purge_audit_before(timestamptz)`. Test that `ocr_app` gets a permission error on `UPDATE audit_log` and can call the purge function.
- [x] 4.3 Implement the `ocr-backend migrate` subcommand and the `DB_AUTO_MIGRATE` flag. On startup with pending migrations and the flag off, exit with a clear error. Test both paths.
- [x] 4.4 Commit `.sqlx/` offline query data and add a `make sqlx-prepare` target. Verify `SQLX_OFFLINE=true cargo build` succeeds.

## 5. Audit module

- [x] 5.1 Implement `audit::record(actor, action, target, source_ip, outcome, details)` with a fixed action enum (`auth.login`, `auth.logout`, `user.*`, `client.*`, `job.submit`, `job.download`, …) and a details-sanitizer that drops any key named like password, token, secret, or signature. Unit-test the sanitizer. Integration-test that an entry is written.
- [x] 5.2 Implement the audit retention task (daily, `AUDIT_RETENTION_DAYS`, via the purge function). Integration-test that old rows are purged and recent ones kept.

## 6. OCR Gateway client

- [x] 6.1 Implement the gateway signer: `"<ts>:<METHOD>:<path>"` → lowercase hex HMAC-SHA256, query excluded, path relative to the base unless `OCR_GATEWAY_SIGN_BASE_PATH=true`. Unit-test the documented vector `1704470400:POST:/api/ocr/upload`, query stripping, and both prefix modes.
- [x] 6.2 Build the fake gateway test harness (`backend/tests/support/fake_gateway.rs`, also built as bin `fake-gateway` behind a cargo feature for e2e):
  - verifies our signatures and a ±120 s window
  - scriptable responses for upload, SSE sequences (success path, queued path, mid-stream drop), progress sequences, download bodies per format, 401/403/429/5xx, slow responses, and webhook-delivery listing

  Verify with a self-test that a correctly signed request passes and a bad one gets 401.
- [x] 6.3 Implement the unary `reqwest` client: rustls, no redirects, connect/request/upload timeouts from config, fresh signature per attempt, and retry with full-jitter backoff for idempotent GETs only. Map 401/403 to `GATEWAY_AUTH_FAILED` (no retry, counter++, error log with clock/IP/key hint). Test against the fake gateway: 503→retry→success, 401→no retry, and redirects not followed.
- [x] 6.4 Implement upload: multipart with the configurable file field name (`OCR_GATEWAY_UPLOAD_FILE_FIELD`) and no email field. Parse `projectId`/`traceId`; a missing `traceId` gives `GATEWAY_BAD_RESPONSE`, a post-send timeout gives `GATEWAY_UPLOAD_UNCERTAIN` with no retry. Test each outcome.
- [x] 6.5 Implement the SSE consumer (separate client, idle-read timeout 90 s) yielding upstream status values, and the progress poller parsing all documented fields. Test the success path, queued path, early drop, and progress JSON parsing.
- [x] 6.6 Implement download as a byte stream with the configurable format parameter (`OCR_GATEWAY_DOWNLOAD_FORMAT_PARAM`), and the webhook-delivery listing (`page`/`size` query unsigned). Test that the stream passes through without buffering the full body, and that listing parses.
- [x] 6.7 Implement the `ocr-backend check-gateway` CLI. It makes one signed read-only call and prints only `OK` / `AUTH` / `NETWORK` / `TLS` / `HTTP <code>`. Test against the fake gateway, and assert stdout/stderr never contain the key or secret.
- [x] 6.8 Add gateway metrics (calls by endpoint and outcome, latency, `gateway_auth_failures_total`). Verify the metric names appear on `/metrics` after the fake-gateway tests.

## 7. Document validation

- [x] 7.1 Add test fixtures under `backend/tests/fixtures/`: 1-, 20-, and 21-page PDFs, a PDF that needs a password to open, a permission-restricted PDF that opens without one (printing/copying blocked), a corrupt PDF, a 3-frame TIFF, a PNG, a JPEG, a PNG declaring 100000×100000, and a non-document renamed `.pdf`. Verify the files exist and open correctly in a standard viewer where applicable.
- [x] 7.2 Implement the multipart extractor: exactly one `file` part (others give 400), streaming read under `OCR_MAX_UPLOAD_BYTES` (413 `PAYLOAD_TOO_LARGE`), and filename sanitization (basename, strip control and bidi characters, ≤200 chars). Unit-test sanitization cases and an integration test for 413.
- [x] 7.3 Implement type detection (`infer`, allowlist, 415 `UNSUPPORTED_MEDIA_TYPE`) and page counting in `spawn_blocking` with a 10 s timeout:
  - PDF via lopdf: a PDF that needs a password to open gives `DOCUMENT_ENCRYPTED`; one that opens without a password (owner password or permission restrictions only) is accepted and counted
  - TIFF: count IFDs, capped at max+1
  - PNG/JPEG: one page, plus the header-only pixel guard (`IMAGE_TOO_LARGE`)

  Test every fixture's expected outcome, including `DOCUMENT_ENCRYPTED`, `DOCUMENT_UNREADABLE`, and the permission-restricted PDF being accepted.
- [x] 7.4 Enforce `OCR_MAX_PAGES` → 422 `PAGE_LIMIT_EXCEEDED {pages, maxPages}`. Test the 20-page pass and 21-page reject under the default, and a 6-page reject under `OCR_MAX_PAGES=5`.

## 8. Job engine

- [x] 8.1 Implement the job repository and status model (`submitting|processing|queued|completed|failed`). Include the guarded transition SQL (terminal immutability, `last_event_at` ordering) and `job_events` history. Integration-test that a late update can't change `completed` and that an older `occurred_at` is ignored.
- [x] 8.2 Implement the submit flow (design D7):
  - upload semaphore, giving 503 `BUSY` + `Retry-After` when saturated
  - active-job cap per principal, giving 429 `TOO_MANY_ACTIVE_JOBS`
  - insert, gateway upload, store the trace, return 202 `{id, status, pages}`; a gateway down gives 502 `GATEWAY_UNAVAILABLE` and a `failed` job
  - an audit `job.submit` entry

  Test each path with the fake gateway. Assert no document bytes exist in the DB or the temp dir afterward.
- [x] 8.3 Implement the tracker:
  - leases (claim with `FOR UPDATE SKIP LOCKED`, renew, expire)
  - SSE first, then progress polling with jitter on `QUEUED`, a stream drop, or recovery
  - status mapping table (D7) and `OCR_MAX_TRACKING_SECS` → `GATEWAY_TIMEOUT`
  - sweeper for restart recovery

  Integration-test the success path, the queued→polling→success path, the drop→polling path, the tracking timeout, and lease takeover after a simulated crash (two tracker instances, exactly one tracks).
- [x] 8.4 Implement fan-out: `pg_notify('job_updates', id)` after commit, one `PgListener` per instance → `broadcast`. Implement the per-job SSE endpoint: current state on connect, updates, 15 s keep-alive, close after terminal, re-read on lag. Integration-test subscribing mid-flight and after completion, and that an update made through a second app instance reaches a subscriber on the first.
- [x] 8.5 Implement read and list. Ownership is enforced in SQL; non-owned gives 404 `JOB_NOT_FOUND`. List uses cursor pagination (newest first, limit ≤100). Responses never include `traceId`/`projectId`. Test cross-owner 404, pagination over 45 jobs, and absence of the upstream ID fields.
- [x] 8.6 Implement result download passthrough:
  - format allowlist; others give 400 `UNSUPPORTED_FORMAT`; a non-completed job gives 409 `JOB_NOT_COMPLETED`; gateway 404/410 gives 410 `RESULT_UNAVAILABLE`
  - our own `Content-Type`, `Content-Disposition` (RFC 5987 sanitized stem), `Cache-Control: no-store`, `nosniff`
  - an audit `job.download` entry with the format

  Test txt then docx with no upload call made (fake-gateway call log).
- [x] 8.7 Implement the job retention task (`JOB_RETENTION_DAYS`, cascades to `job_events`; audit untouched). Test that a 31-day-old job is purged while its audit rows remain.

## 9. Machine-client authentication and `/api/v1`

- [x] 9.1 Implement secret crypto: generate 256-bit secrets, AES-256-GCM encrypt/decrypt under `APP_MASTER_KEY` with a per-row nonce and `key_version`. Unit-test the round-trip, that a wrong key fails, and that ciphertext ≠ plaintext.
- [x] 9.2 Implement the machine-client service:
  - create returns `client_id` + secret once, and later reads never include the secret
  - rotate keeps the old secret valid until `valid_until` = now + grace
  - revoke; update name, IP allowlist, and rate limit
  - audit for create, rotate, and revoke

  Integration-test each operation, and confirm the DB holds no plaintext secret.
- [x] 9.3 Implement the canonical-request v1 builder and verifier extractor (D4): header shape, ±`MACHINE_SIG_WINDOW_SECS`, active client, body SHA-256, constant-time HMAC against the current then grace secret, and nonce insert-or-reject. Every failure gives the identical 401 `UNAUTHORIZED`, with the reason in logs and the `machine_auth_failures_total{reason}` metric. Unit-test canonical-string vectors (sorted, encoded query). Integration-test valid, tampered body, stale timestamp, replayed nonce, revoked client, and rotation overlap.
- [x] 9.4 Implement trusted-proxy client-IP resolution (`TRUSTED_PROXIES`) and the per-client CIDR allowlist (403 `FORBIDDEN`). Test an allowed IP, a disallowed IP, and a spoofed `X-Forwarded-For` from an untrusted peer.
- [x] 9.5 Add per-client `governor` rate limiting → 429 `RATE_LIMITED` + `Retry-After`, and a minutely `client_nonces` sweeper. Test a burst over the limit, and that expired nonces are removed.
- [x] 9.6 Mount the `/api/v1` job routes (submit, list, read, events, result) on the machine extractor only. Test that a session cookie alone gets 401, and run an end-to-end signed submit → SSE → download against the fake gateway.
- [x] 9.7 Write `docs/machine-api.md`: the auth scheme, canonical string, a fixed test vector (dummy secret), curl+openssl, Python, and Node signing examples, the endpoint reference, error codes, and limits. Verify the doc's test vector matches the unit test, and that the Python example run against the fake gateway succeeds.

## 10. User authentication and `/api/web`

- [x] 10.1 Implement password hashing (Argon2id with D5 params, configurable) and the policy (≥12 chars, embedded top-10k common list) → 422 `WEAK_PASSWORD`. Unit-test hashing/verification and that `password1234` is rejected.
- [x] 10.2 Implement sessions: 32-byte token, SHA-256 at rest, `__Host-ocr_session` cookie attributes, idle and absolute expiry, throttled `last_seen_at`, logout invalidation, and invalidate-all on disable or password change. Integration-test the cookie attributes, idle expiry, replay after logout, and disable-kills-session.
- [x] 10.3 Implement login: dummy-hash timing equalization, generic `INVALID_CREDENTIALS`, per-IP bucket, and per-username failure counter with exponential `locked_until` → 429. Audit success and failure (no password). Test unknown user ≡ wrong password, lockout after 5 failures even with the correct password, and the audit entries.
- [x] 10.4 Implement the CSRF layer for unsafe methods on `/api/web`: `X-CSRF-Token` must match the session, and `Origin == PUBLIC_ORIGIN` (or `Sec-Fetch-Site: same-origin`); otherwise 403 `CSRF_FAILED`. Implement `GET /api/web/session` returning user, role, and CSRF token. Test a missing token, a wrong token, a cross-origin `Origin`, and the valid path.
- [x] 10.5 Implement role guards. Implement admin user management (create, reset password, change role, disable/enable) with the last-admin protection → 409 `LAST_ADMIN`, and `POST /api/web/me/password`, all audited. Test a non-admin getting 403 and the last-admin guard.
- [x] 10.6 Implement the `ocr-backend create-admin --username <u>` CLI. It reads the password from the TTY (no echo) or `--password-file`, never from argv. Verify it works on an empty DB and that the password never appears in process args or logs.
- [x] 10.7 Mount the `/api/web` routes: public `GET /config` (`maxPages`, `maxUploadBytes`, `acceptedTypes`), auth, and job routes on the session extractor only. Test that `/config` reflects `OCR_MAX_PAGES=10`, that a machine signature alone gets 401 on web routes, and that no sign-up route exists.

## 11. Admin APIs

- [x] 11.1 Expose machine-client admin endpoints (create shows the secret once, list, get, patch, rotate, revoke) under `/api/web/admin/clients`. Integration-test that the secret appears only in the create response.
- [x] 11.2 Expose `GET /api/web/admin/jobs` (all owners, metadata only, paginated) and `GET /api/web/admin/audit` (filter by action, actor, and time range; paginated). Test that a non-admin gets 403 and that the `client.revoke` filter returns the expected rows.

## 12. Gateway webhooks (opt-in)

- [x] 12.1 Mount `POST /webhooks/ocr` only when `OCR_WEBHOOK_ENABLED=true`, with method, content-type, and body-size (`OCR_WEBHOOK_MAX_BODY_BYTES`) checks before verification. Test that it is 404 when disabled and 413 for a 1 MiB body.
- [x] 12.2 Implement verification over the raw bytes `ts + ":" + body` with the gateway secret, a ±300 s window first, and constant-time compare → 401. Then insert into `webhook_events` with `ON CONFLICT DO NOTHING` and ack 200. Test a valid signature, a re-serialized body giving 401, a missing signature giving 401, a 301 s-old delivery giving 401, and a duplicate `eventId` giving 200 both times.
- [x] 12.3 Implement the event processor (notify + 30 s sweep). It resolves the trace from `payload.traceId`, then `payload.taskId`, applies the guarded transition with `occurredAt`, and marks unmatched events. Test that out-of-order `OCR_QUEUED` after `OCR_SUCCESS` keeps the job `completed`, and that an unmatched trace is recorded without job changes.
- [x] 12.4 Implement the delivery monitor:
  - poll the listing every `OCR_WEBHOOK_DELIVERY_POLL_SECS`
  - `webhook_deliveries{status}` gauges
  - a warn log per newly seen `EXHAUSTED` `eventId`
  - cached listing served at `GET /api/web/admin/webhook-deliveries`

  Test against a fake-gateway listing containing an `EXHAUSTED` delivery.
- [x] 12.5 Document webhook enablement in `docs/operations.md`: the public URL requirements, registering with the gateway admin, the flag, and the Caddy route. Verify the steps match the implemented flag and route.

## 13. Frontend foundation

- [x] 13.1 Configure `next.config.ts` (standalone, `poweredByHeader: false`) and `middleware.ts` (named `proxy.ts` since Next 16; the static security headers are set in `next.config.ts` so they also cover assets):
  - per-request CSP nonce with the D6 policy
  - `nosniff`, `Referrer-Policy`, `Permissions-Policy`
  - redirect to `/login` when the session cookie is absent

  Verify with `curl -I` on the built app that the headers are present and that a protected path without a cookie redirects.
- [x] 13.2 Add the ESLint rule banning `dangerouslySetInnerHTML` and `eval`, and self-host Noto Sans Bengali via `next/font/local`. Verify `pnpm lint` fails on a planted `dangerouslySetInnerHTML` and that the built pages make no third-party font requests.
- [x] 13.3 Implement `lib/api.ts`: same-origin fetch, CSRF token fetched from `/api/web/session` and attached to unsafe methods, error `code` → Bangla/English message map (including `PAGE_LIMIT_EXCEEDED` with pages/max), and 401 → redirect to login. Implement the safe return-to helper (only a single leading `/`). Vitest-test the CSRF header attachment, the error mapping, and that the return-to helper rejects `https://evil.example` and `//evil.example`.

## 14. Frontend user features

- [x] 14.1 Build the login page and app shell with role-aware navigation. Vitest/Testing Library: the error message on bad credentials, and admin links hidden for the `user` role.
- [x] 14.2 Build the upload page. It reads `/api/web/config` at runtime and shows max pages, size, and types. Drag-and-drop or choose one file, with client-side size and type checks, and show server errors. Tests: the limits displayed come from the mocked config, an oversized file triggers no request, and a `PAGE_LIMIT_EXCEEDED` message is shown.
- [x] 14.3 Build the job detail page:
  - `EventSource` progress with backoff reconnect and polling fallback; "x / y pages" when known
  - result preview in `<pre>` (text node only)
  - txt and docx download buttons

  Tests: status transitions render, and `<script>` in OCR text renders literally with no script node created.
- [x] 14.4 Build the job history page (own jobs, paginated, status badges, link to detail). Test pagination with a mocked API.

## 15. Frontend admin features

- [x] 15.1 Build the admin users page (create, reset password, change role, disable/enable, last-admin error shown). Test the form flows with a mocked API.
- [x] 15.2 Build the admin machine-clients page: create shows the secret once with a copy button and a warning, plus rotate (new secret once), revoke, and edit allowlist and rate limit. Test that the secret is visible only right after create/rotate, and gone after closing or reloading.
- [x] 15.3 Build the admin webhook-deliveries and audit-log pages (filters, pagination), and a not-authorized page for non-admins on direct navigation. Test that a non-admin sees not-authorized.

## 16. Deployment packaging and operations docs

- [x] 16.1 Write `backend/Dockerfile`: multi-stage, `SQLX_OFFLINE=true`, `gcr.io/distroless/cc-debian12:nonroot`, with `migrate`, `create-admin`, and `check-gateway` usable through the same image. Verify `docker build` succeeds, and that `docker run --rm <img> --help` runs as a non-root UID.
- [x] 16.2 Write `frontend/Dockerfile`: multi-stage pnpm build, standalone runtime as user `node`. Verify the build succeeds, the container serves `/login`, and `id -u` ≠ 0.
- [x] 16.3 Write `deploy/Caddyfile`:
  - HTTPS with ACME or an operator cert (env-selectable), HTTP→HTTPS redirect, HSTS, and the `Server` header stripped
  - routes `/api/*`, `/healthz`, `/readyz`, and `/webhooks/ocr` → backend; `/` → frontend; never `/metrics`
  - a coarse per-IP rate limit

  Verify `caddy validate` passes.
- [x] 16.4 Write the root `docker-compose.yml`:
  - services `caddy`, `frontend`, `backend`, `db`, and one-shot `migrate`
  - networks `edge` and `data` (`internal: true`); only Caddy publishes ports. Each network pins its subnet (`OCR_EDGE_SUBNET` 172.20.151.0/27, `OCR_DATA_SUBNET` 172.20.152.0/27) through `ipam`, and the project `name:` is pinned. Docker's default pool (172.18.0.0/16) disconnects the host's SSH clients
  - `read_only`, `tmpfs`, `cap_drop: [ALL]`, `no-new-privileges`, healthchecks
  - `env_file: .env`, secrets via `./secrets/*`
  - an `e2e` profile that swaps in the `fake-gateway`

  Verify that `docker compose config` is valid, that after `up` only Caddy ports are bound (`docker compose ps`/`ss -ltn`), and that `/metrics` through Caddy returns 404.
- [x] 16.5 Write `docs/operations.md` and the root `README.md`:
  - architecture, provisioning secrets locally (never via chat or VCS), NTP and egress-IP whitelist requirements
  - first-run steps (migrate → create-admin → check-gateway → up)
  - runbooks: rotating the gateway secret, rotating `APP_MASTER_KEY` (re-encrypt via `key_version`), rotating or revoking machine clients, enabling webhooks, backup/restore and rollback, and responding to `GATEWAY_AUTH_FAILED` and `EXHAUSTED` alerts

  Verify each command in the first-run steps runs as written against the `e2e` profile.

## 17. End-to-end verification

- [x] 17.1 Add a Playwright smoke suite against `docker compose --profile e2e`. Flow: admin bootstrap → login → upload a 1-page PNG → live progress → preview → download txt and docx → upload a 21-page PDF (expect page-limit message) → admin creates a machine client and sees the secret once → signed `/api/v1` submit via the Python example from `docs/machine-api.md`. Verify the suite passes locally and is wired into `make e2e`.
- [x] 17.2 Run `make check`, `scripts/scan-bundle-for-secrets.sh` on the production frontend build, and a header check (`curl -sI https://localhost` → HSTS, CSP, nosniff, no `Server` version). Verify all pass, and record the results in the change notes.
- [ ] 17.3 **Operator-run, with real credentials provisioned locally and not shared with the agent:**
  - run `ocr-backend check-gateway` against `https://ocr.bangla.gov.bd/dev` and flip `OCR_GATEWAY_SIGN_BASE_PATH` if it reports `AUTH`
  - do one supervised dev upload to confirm the upload field name, download parameter, SSE values, and failure statuses (design Open Questions 1–6)
  - update the defaults and the fake gateway if any assumption was wrong

  Verify that a real 1-page document completes and downloads in both formats.

## 18. Internal gateway host (added 2026-11-15)

- [x] 18.1 Support HTTP Basic auth in front of the gateway. The internal host `http://172.22.11.242/dev` answers `401` with `WWW-Authenticate: Basic realm="Realm"` (nginx `auth_basic`) to every unauthenticated request under `/dev/`:
  - optional `OCR_GATEWAY_BASIC_AUTH`(`_FILE`) = `username:password`, validated without echoing the value; empty means off
  - the client adds a sensitive `Authorization: Basic` header to every signed call
  - compose mounts `secrets/ocr_gateway_basic_auth`; `init-secrets.sh` creates it empty
  - the fake gateway can demand Basic auth (`basic_auth`, `FAKE_GATEWAY_BASIC_AUTH`) like nginx does

  Verify with tests (config validation, every endpoint through the fake proxy, `check-gateway` reading the file prints `OK`, and without it prints `AUTH`), and that `make check` passes.
- [x] 18.2 **Operator-run:** get `check-gateway` to print `OK` against `OCR_GATEWAY_BASE_URL=http://172.22.11.242/dev`. Leave `secrets/ocr_gateway_basic_auth` empty: the `Basic realm="Realm"` 401 turned out to be the gateway application rejecting the API key (see 18.4), not a proxy password. This is also the first real signed call, so 17.3 continues from here.

- [x] 18.3 Make `make e2e` safe on the deploy host. It shared the compose project `ocr-service` with the real stack, so its `down -v` would have deleted the real database volume, and it re-tagged the deployment's `:local` images. Now: own project `ocr-e2e` (refused if set to the real name), subnets 172.20.153.0/27 and 172.20.154.0/27, images tagged `:e2e` (`OCR_IMAGE_TAG`), exported `COMPOSE_*` variables overridden, and the documented backup runs inside `.e2e/`. Verify `make e2e` passes and the real stack's containers, volume, networks, images, `.env`, and `secrets/` are unchanged.

- [x] 18.4 Align the client with OCR API doc V3.0 (handed over 2026-11-15):
  - send the upload's `projectId` on status stream, progress and download (the doc marks it required on all three); the tracker reads it from `jobs.upstream_project_id`
  - download parameter `outputFileType` (new default of `OCR_GATEWAY_DOWNLOAD_FORMAT_PARAM`) and required `layoutAlgorithm` (`OCR_GATEWAY_LAYOUT_ALGORITHM`, `1` or `2`, default `1`, anything else is a startup error)
  - the fake gateway answers 400 when `projectId`, `outputFileType` or `layoutAlgorithm` is missing or invalid (`FAKE_GATEWAY_FORMAT_PARAM` names the format parameter)
  - correct the operations runbook: a Spring Security `Basic realm="Realm"` 401 means a rejected API key, not a proxy password

  Verify with tests (config validation, the exact query on every call, query still unsigned, tracker sends the stored `projectId`), `make backend-check`, and `make e2e`.

## Workflow follow-up

- Once implementation and review are complete, archive the change with `/opsx:archive` so the seven capabilities become main specs under `openspec/specs/`.
- Check that the archived specs carry their `## Purpose` sections and that `openspec validate --strict` passes on the main specs.
