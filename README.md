# internal-ocr-service

One hardened internal service in front of the government **Bangla OCR Gateway (V3.0)**.
It holds the gateway credentials, enforces our own limits, and offers OCR to two kinds of
consumer: backend systems through a signed API, and staff through a web UI.

- **Why it exists:** the gateway needs a per-client key and secret, HMAC-signed requests,
  and IP whitelisting. Those cannot be handed to every application or browser.
- **What it enforces:** at most `OCR_MAX_PAGES` pages (default 20), `OCR_MAX_UPLOAD_BYTES`
  (25 MiB), only PDF / PNG / JPEG / TIFF judged by content, a cap on concurrent jobs per
  caller, ownership isolation, and an append-only audit log.
- **What it never does:** store documents or OCR results (results are fetched from the
  gateway on demand), expose gateway credentials to a browser or integrator, or accept
  password-based or bearer-token access to the machine API.

```text
 browsers / integrators ── HTTPS ──► Caddy ──┬── UI ──► Next.js frontend
                                              └── API ─► Rust backend ──signed──► OCR Gateway
                                                              └──────► PostgreSQL
```

| Directory | What |
|---|---|
| `backend/` | Rust (axum, sqlx). The only gateway client; machine API `/api/v1`, web API `/api/web`, job tracker, webhooks. |
| `frontend/` | Next.js UI: upload with live progress, history, admin screens. Holds no secrets. |
| `deploy/` | Caddy configuration and image. |
| `docs/` | [Operations guide](docs/operations.md), [machine API](docs/machine-api.md). |
| `openspec/` | The specs, design, and task list this was built from. |
| `scripts/` | Dev, e2e, secrets, and scanning helpers. |

## Deploying

Read the [operations guide](docs/operations.md). In short:

```sh
cp .env.example .env && chmod 600 .env       # edit PUBLIC_ORIGIN, OCR_PUBLIC_HOST, OCR_TLS_MODE
scripts/init-secrets.sh                      # then write the gateway files yourself
docker compose run --rm migrate
docker compose run --rm backend create-admin --username admin
docker compose run --rm backend check-gateway    # must print OK
docker compose up -d
```

You need a whitelisted egress IP, NTP-synchronized clocks, and a DNS name. **Secrets are
created only on the server, never pasted into chat or committed.**

## Integrating

Backend systems call `/api/v1` with HMAC-signed requests. The
[machine API guide](docs/machine-api.md) has the signing scheme, a test vector, and
working Python, Node.js, and curl examples.

## Developing

Rust runs natively if installed, otherwise in a pinned container (`scripts/cargo.sh`).
Node uses `corepack pnpm`.

| Command | What |
|---|---|
| `make check` | The whole quality gate: fmt, clippy, tests, `cargo deny`, lint, typecheck, frontend tests, `pnpm audit`. |
| `make test` | Backend tests. Starts a throwaway Postgres on a pinned Docker network (`scripts/dev-db.sh`). |
| `make sqlx-prepare` | Regenerate `backend/.sqlx` after changing a query. |
| `make scan-bundle` | Build the frontend and scan it for leaked secrets. |
| `make e2e` | Build the compose stack with a **fake OCR gateway** and dummy secrets, then drive the UI with Playwright. |

`scripts/e2e.sh up|verify|test|down` runs the stages separately. The e2e stack publishes
only on `127.0.0.1:18443`. It is safe to run next to a real deployment: it is its own
compose project (`ocr-e2e`, with networks on 172.20.153.0/27 and 172.20.154.0/27 and
images tagged `:e2e`), so `down` deletes only its own containers and volumes.

> **Docker networks:** every network here pins a `172.20.X.0/27` subnet (see
> `.env.example`). A network created without one gets 172.18.0.0/16 and disconnects SSH
> sessions on this host.
# internal-ocr-service
