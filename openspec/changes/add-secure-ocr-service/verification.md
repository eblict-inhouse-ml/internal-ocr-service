# Verification notes

Recorded on 2026-11-04 for task 17.2. Everything below was run against the code in this
directory; secrets in these runs were dummy values.

## `make check`: exit 0

| Gate | Result |
|---|---|
| `cargo fmt --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace` | 35 suites, **273 passed, 0 failed** (Postgres 16, in-process fake gateway) |
| `cargo deny check` | advisories ok, bans ok, licenses ok, sources ok |
| `pnpm lint` / `pnpm typecheck` | clean |
| `pnpm test` (Vitest) | 11 files, **54 passed** |
| `pnpm audit --prod` | No known vulnerabilities found |

## Production bundle scan

`make scan-bundle` (build, then `scripts/scan-bundle-for-secrets.sh frontend/.next`):
`bundle scan OK (3 secret value(s) checked)`. No gateway key, gateway secret, master key,
or `OCR_GATEWAY_` identifier appears in the built frontend.

## Response headers (`curl -skI https://localhost:18443/login`, e2e stack)

```text
HTTP/2 200
content-security-policy: default-src 'self'; script-src 'self' 'nonce-<per-request>' 'strict-dynamic'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'
permissions-policy: camera=(), microphone=(), geolocation=(), payment=(), usb=(), interest-cohort=()
referrer-policy: strict-origin-when-cross-origin
strict-transport-security: max-age=31536000
x-content-type-options: nosniff
cache-control: private, no-cache, no-store, max-age=0, must-revalidate
```

No `Server`, no `X-Powered-By`, no `Alt-Svc`. Plain HTTP answers `308` to HTTPS.

## `make e2e`: exit 0 (clean build, then teardown leaving nothing behind)

1. First-run commands from `docs/operations.md`, run **as written**: `migrate`,
   `create-admin` (through a real terminal prompt), `check-gateway` (prints `OK`), `up -d`.
2. Stack checks: only Caddy publishes ports (loopback only in e2e); `data` network is
   internal; both networks keep their pinned subnets (172.20.151.0/27, 172.20.152.0/27);
   every container is read-only, has all capabilities dropped, `no-new-privileges`, and a
   non-root process user; `/metrics` and `/metrics/x` are 404 through Caddy;
   `/webhooks/ocr` is 404 while disabled; `/healthz`, `/readyz`, `/login` are 200.
3. Runbook blocks from `docs/operations.md` run as written: master-key rotation (`rekey`)
   and `pg_dump` backup. A restore of the dump into a scratch database was checked by hand
   (10 tables, both admin users).
4. Playwright (Chromium, 6 tests): redirect to login and bad credentials; Bangla default;
   login, upload, live status, preview, TXT and DOCX downloads; 21-page PDF rejected with
   the page-limit message; admin creates a machine client and sees the secret once, then
   the **Python example from `docs/machine-api.md`** submits a job through the signed API
   and the audit log shows its `job.submit` and `job.download`; sign-out ends the session.

`docs/machine-api.md`'s Python, Node.js and curl examples are also executed by the backend
test suite (`tests/docs_examples.rs`) against a live in-process server.

## Decisions and deviations made while implementing

- **PDF encryption (user decision):** a PDF that opens without a password is accepted even
  if printing or copying is restricted; only password-to-open PDFs get `DOCUMENT_ENCRYPTED`.
  Spec, design D9 and tasks 7.1/7.3 were updated.
- **`proxy.ts`, not `middleware.ts`:** Next 16 renamed it. Static security headers live in
  `next.config.ts` so they also cover assets.
- **Allowlist check order (design D4):** the per-client IP allowlist runs after the
  signature check so unauthenticated callers cannot probe allowlists (403 only for an
  authenticated caller).
- **Added `rekey`:** the master-key rotation runbook needed a re-encryption command, which
  design D4 implied (`key_version`) but no task covered.
- **Added `healthcheck`:** the distroless image has no shell or curl for container health checks.
- **Added `OCR_GATEWAY_ALLOW_INSECURE` (default off):** permits an `http://` gateway URL
  only so the e2e profile can use the plain-HTTP fake gateway. The server logs a warning
  when it is on. Never enable it against the real gateway.
- **Secrets as files in compose:** the five secrets are mounted per service from
  `./secrets/*` (`scripts/init-secrets.sh`), so the runtime backend never receives the
  Postgres owner password. `.env` carries plain configuration only.
- **Caddy image** is built with `xcaddy` and the `caddy-ratelimit` module (the stock image
  has no rate limiter), runs as an unprivileged user, and does not advertise HTTP/3.
- **Playwright 1.64.1** (exact), because Playwright below 1.55.1 carries an advisory that
  `pnpm audit --prod` reports through Next's optional peer dependency.

## Bugs the end-to-end run caught

- The login form requested a CSRF token before signing in, which is a 401 when signed out,
  so a user would have seen "session expired" instead of the real login result.
- The Caddy container ran as root, and the copied binary's file capability stopped it
  starting once capabilities were dropped.
- The first draft of the master-key runbook would have destroyed the old key if a step was
  repeated; it now carries a warning.

## Not verified here

Task 17.3 needs real gateway credentials provisioned by the operator, and a supervised
upload to confirm the upstream field names, the download parameter, SSE status values, the
failure statuses, and whether the `/dev` prefix is signed (design, Open Questions 1-6).

## Task 18.1: proxy Basic auth (2026-11-15)

Why: the internal gateway host `http://172.22.11.242/dev` (reachable, unlike
`ocr.bangla.gov.bd` from this server) answers every request under `/dev/` with
`401` and `WWW-Authenticate: Basic realm="Realm"`, so `check-gateway` printed `AUTH`
with signing alone. `OCR_GATEWAY_SIGN_BASE_PATH=true` also gave `AUTH`.

- `make fmt-check`, `make clippy` (`-D warnings`), `make deny`: pass.
- `make test`: 284 passed, 0 failed. New: three config tests (off by default and with an
  empty file; colons kept in the password; malformed values named without the value),
  three gateway tests against the fake in Basic-auth mode (all five endpoints pass with
  the credential; missing or wrong credential gives `GATEWAY_AUTH_FAILED` / `AUTH`; no
  `Authorization` header when unset), and a `check-gateway` binary test that reads
  `OCR_GATEWAY_BASIC_AUTH_FILE` (`OK` with it, `AUTH` without, no credential printed).
- `docker compose config` is valid with `secrets/ocr_gateway_basic_auth` mounted; the
  rebuilt image runs `check-gateway` with the empty file (still `AUTH`, as expected).
- `make e2e` was not run at first: it used the same compose project (`ocr-service`) as
  the deployment on this host, so its `down -v` would have deleted the real database
  volume and touched the shared `ocr-service_edge` network. Fixed in task 18.3 (below).

## Task 18.3: e2e isolated from the deployment (2026-11-15)

- `make e2e`: exit 0. Project `ocr-e2e`, networks 172.20.153.0/27 and 172.20.154.0/27
  (data internal), all five containers read-only, `cap_drop: ALL`, non-root; every Caddy
  check ok; the docs blocks (first run, master-key rotation, backup) ran; Playwright 6/6.
- A snapshot taken before and after the run is identical: the real stack's containers and
  start times, the `ocr-service_dbdata` volume, `ocr-service_edge` (still with the gateway
  nginx attached) and `ocr-service_data`, the `:local` image IDs, and a digest of `.env`
  and `secrets/`. The run left no `ocr-e2e` containers, volumes, networks, or routes; only
  the `:e2e` images stay as build cache.
- `OCR_E2E_PROJECT=ocr-service scripts/e2e.sh` refuses to start (exit 2).

## Task 18.4: OCR API doc V3.0 query parameters (2026-11-16)

Why: the operator handed over OCR API doc V3.0. It marks `projectId` required on SSE
status, progress and download, and names the download parameters `outputFileType`
(`txt`|`docx`) and `layoutAlgorithm` (`1`|`2`, required). The client sent none of these
(download used `format=`). The same doc uses no HTTP Basic auth; the `Basic realm="Realm"`
401 from `172.22.11.242/dev` has Spring Security's default headers and no reason phrase,
so it is the gateway application rejecting the API key (18.1's nginx reading was wrong).
`check-gateway` with Basic off and either `OCR_GATEWAY_SIGN_BASE_PATH` value: still `AUTH`.

- `make backend-check` (fmt, clippy `-D warnings`, test, deny): pass, 287 passed, 0 failed.
  New: `layout_algorithm_accepts_only_1_or_2`, `doc_v3_query_parameters_are_sent_and_unsigned`
  (exact query on all three calls, signatures still valid), `missing_project_id_is_left_out_and_rejected_by_the_gateway`;
  the tracker test asserts every status call carries the stored `projectId`; download tests
  assert `projectId=1&outputFileType=…&layoutAlgorithm=1`.
- `.sqlx` regenerated (`make sqlx-prepare`) for the claim query, which now returns
  `upstream_project_id`.
- `make e2e`: exit 0, Playwright 6/6, against the fake gateway that now answers 400 on a
  missing `projectId`, `outputFileType` or `layoutAlgorithm`.
- Deployed: `ocr-backend:local` rebuilt (previous image kept as `ocr-backend:before-doc-v3`),
  backend recreated healthy with `OCR_GATEWAY_DOWNLOAD_FORMAT_PARAM=outputFileType` and
  `OCR_GATEWAY_LAYOUT_ALGORITHM=1`; `/intOCR/healthz`, `/readyz`, `/login` 200;
  `check-gateway` still `AUTH` (the API key is still rejected upstream).

## Tasks 18.2 and 17.3: the real gateway (checked 2026-12-23)

Read from the running deployment (backend container from 2026-11-22); no document content read.

- 18.2: `check-gateway` against `http://172.22.11.242/dev` prints `OK`, exit 0, with the
  Basic auth file empty and `OCR_GATEWAY_SIGN_BASE_PATH=false`. So `/dev` is not signed.
- 17.3, confirmed by real traffic: 1244 completed jobs among those still retained (oldest 2026-11-25), 1029 of them one page.
  Successful downloads: 1547 `txt` (800 of one-page jobs) and 1046 `docx` (364 of one-page
  jobs). The upload field `file` and the download parameters are therefore right.
- 17.3, SSE and progress values seen: `PING`, `PDF_PROCESSING`, `PDF_PROCESSED`,
  `OCR_PROCESSING`, `QUEUED`, `OCR_SUCCESS`. `PING` and `PDF_PROCESSED` are not in the status
  mapping: they are logged as unknown and treated as processing. Status and the tracking
  deadline stay correct (the stream is left on `QUEUED`; the deadline runs from `created_at`).
- 17.3, still open: no upstream failure status has been seen. The 78 failed jobs are 5
  `GATEWAY_TIMEOUT` (2026-12-07, last status `PDF_PROCESSING`) and 73 `GATEWAY_BAD_RESPONSE`
  (2026-12-15, all one-page `image/tiff`, one machine client). The TIFF jobs failed within
  0.4 s with no trace ID, so the upload itself was refused (HTTP 400 in the logs). No retained
  TIFF job has ever completed, although the API and docs accept TIFF.
