# Proposal

## Why

Teams need OCR for Bangla documents through the government OCR Gateway (V3.0). The gateway requires a per-client API key and secret, HMAC-signed requests, and IP whitelisting. Those credentials cannot be handed to every application or browser that needs OCR. We need one hardened internal service that holds the gateway credentials and enforces our own limits. It offers OCR to two kinds of consumer: backend systems calling an API, and staff using a web UI. It also needs an audit trail.

## What Changes

- New **Rust backend** (`backend/`, axum + tokio + PostgreSQL). It is the only component that talks to the OCR Gateway:
  - Signs every gateway call with `HMAC-SHA256(secret, "<ts>:<METHOD>:<URI>")` and handles upload, SSE status, progress polling, and txt/docx download.
  - Turns gateway processing into durable **OCR jobs**. Each job has an owner, a status history, and on-demand result download in any supported format without reprocessing.
  - Enforces a **maximum page count per document, default 20, set by the `OCR_MAX_PAGES` environment variable**. It also enforces a maximum upload size and accepted file types (PDF, PNG, JPEG, TIFF), all checked on the server before anything reaches the gateway.
  - Offers two authenticated entry points that share the same job engine:
    - **Machine API** (`/api/v1/*`) for backend integrators: per-client API keys, HMAC-signed requests with body hash and nonce, optional per-client IP allowlist.
    - **Web API** (`/api/web/*`) for the frontend: local user accounts (Argon2id), server-side sessions in `__Host-` cookies, CSRF protection, `admin`/`user` roles.
  - **Opt-in webhook receiver** for gateway notifications. It verifies the signature on the raw body with a constant-time compare, enforces a 300 s replay window, deduplicates on `eventId`, and acknowledges quickly while processing asynchronously. It is off by default. SSE plus progress polling stays the primary status path.
  - Operations: health and readiness endpoints, Prometheus metrics, structured logs with secret redaction, an audit log, a data-retention cleanup job, and alerting hooks for EXHAUSTED webhook deliveries.
- New **Next.js frontend** (`frontend/`, App Router, TypeScript, Tailwind):
  - Login, upload with live progress, a safe text preview of results, txt/docx download, and job history.
  - Admin screens for users, machine API clients (secret shown once), and webhook delivery status.
  - Holds no gateway secrets. Reads limits such as max pages at runtime from the backend, so changing the env needs no frontend rebuild.
- New **deployment**: docker compose with a TLS reverse proxy (Caddy), backend, frontend, and PostgreSQL. Also non-root containers, a `.env.example`, and secret loading from env or `*_FILE` mounts. Real secrets are never committed and never pasted into chat.

## Capabilities

### New Capabilities

- `ocr-gateway-client`: Authenticated, signed communication with the OCR Gateway (upload, SSE status, progress, download, webhook-delivery listing), including timeouts, retries, and error mapping.
- `ocr-jobs`: OCR job lifecycle: document validation (type, size, page limit), submission, status tracking, ownership, result retrieval in multiple formats, and retention.
- `machine-client-auth`: Authentication and authorization of backend integrators through per-client API keys, signed requests, replay protection, IP allowlists, and rate limits.
- `user-auth`: Local user accounts, login, sessions, CSRF protection, roles, and admin user management for the web UI.
- `gateway-webhooks`: Opt-in receiver for OCR Gateway webhook events, covering signature verification, replay protection, idempotency, and delivery monitoring.
- `web-frontend`: The Next.js user interface: upload, progress, result preview and download, history, and admin screens.
- `service-operations`: Configuration and secret handling, health and readiness, metrics, logging, audit trail, and deployment packaging.

### Modified Capabilities

None. This is a greenfield project with no existing specs.

## Impact

- **New code**: `backend/` (Rust crate with sqlx migrations), `frontend/` (Next.js app), `deploy/` (compose, Caddyfile), root `.env.example`, `README.md`.
- **External dependency**: OCR Gateway at `https://ocr.bangla.gov.bd/dev` (development). The backend's egress IP must be on the gateway's whitelist. Host clocks must be NTP-synced because of the gateway's 120 s timestamp window.
- **Secrets**: the gateway API key and secret, the app master encryption key (for machine-client secrets), and the database credentials. They are provided by the operator through `.env` (git-ignored, mode 0600) or Docker secrets. They are never shown to the frontend, logged, or shared in chat.
- **Network exposure**: only the reverse proxy is public. The webhook path is exposed only when webhooks are enabled. `/metrics` stays internal.
- **Unknowns to resolve before go-live** (see design.md, Open Questions): some upstream docs tables were lost (upload form fields, download query parameter, SSE/progress parameters, webhook event and header tables), and it is unclear whether the `/dev` base path is part of the signed URI.
