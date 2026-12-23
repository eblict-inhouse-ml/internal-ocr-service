# Operations guide

For the people who deploy and run the service. The API for integrators is in
[machine-api.md](machine-api.md).

## Architecture

```text
 browsers / integrators ── HTTPS :443 ──► Caddy ──┬── /            ──► frontend (Next.js, no secrets)
                          (HTTP :80 redirects)     └── /api/*, /healthz, /readyz,
                                                       /webhooks/ocr ──► backend (Rust)
                                                                          │   │
                                                      signed HTTPS ◄──────┘   └──► Postgres
                                                      OCR gateway               (internal network)
```

- **Caddy** is the only container that publishes ports. It terminates TLS, adds HSTS,
  rate-limits per client address, and never routes `/metrics`.
- **backend** is the only holder of the gateway credentials and the only component that
  talks to the OCR gateway. It also runs the job tracker and the opt-in webhook receiver.
- **frontend** serves the UI. It holds no secrets and no authorization logic.
- **db** (Postgres 16) lives on an internal Docker network with no egress and no
  published port.
- Two Docker networks, both with **pinned subnets** (`.env`: `OCR_EDGE_SUBNET`
  172.20.151.0/27, `OCR_DATA_SUBNET` 172.20.152.0/27). Never let Docker pick a subnet:
  its default pool, 172.18.0.0/16, takes the route back to SSH clients on this host and
  disconnects them. Check `ip -4 route` before changing them.

All containers run as a non-root user with a read-only root filesystem, no Linux
capabilities, and `no-new-privileges`.

## Requirements

- **Docker** with the compose plugin.
- **A stable egress IP.** The OCR gateway accepts calls only from whitelisted
  addresses. Ask the gateway administrators to whitelist the address this host reaches
  the internet from. A missing whitelist entry shows up as `GATEWAY_AUTH_FAILED`.
- **Accurate clocks (NTP).** The gateway rejects requests whose timestamp is more than
  120 seconds off, and webhooks and machine clients have 300-second windows. Run
  `chrony` or `systemd-timesyncd` on the host and alert on drift.
- **A DNS name and certificate** for the public host (see `OCR_TLS_MODE` in `.env`).

> **Non-standard ports:** Caddy redirects plain HTTP to `https://<host>/…` on port 443.
> If you publish HTTPS on another port (`OCR_HTTPS_PORT`), put another load balancer in
> front, or keep 80/443 for this stack.

## Behind the shared gateway nginx (`/intOCR`)

On this server the service is published by the gateway nginx
(`~/server_ctl/eblict-gateway-nginx-docker`) at `https://gateway.bangla.gov.bd/intOCR/`
instead of by Caddy. It is already wired up on the live nginx; the pieces are:

- **`.env`:** `PUBLIC_ORIGIN=https://gateway.bangla.gov.bd` and `OCR_BASE_PATH=/intOCR`.
  Always browse via that host name: the CSRF check compares the browser's `Origin` to
  `PUBLIC_ORIGIN`, so the server's IP address would be refused at login.
- **Network:** `scripts/create-edge-network.sh` creates `ocr-service_edge` once, on its pinned
  subnet 172.20.151.0/27. The nginx compose file lists it as an external network, so nginx
  starts whether or not this stack is up (a stopped stack gives 502 on `/intOCR` only).
- **Compose:** start the stack without Caddy and with that external network:

  ```sh
  export COMPOSE_FILE=docker-compose.yml:docker-compose.gateway.yml
  docker compose build        # the prefix is baked into the frontend
  docker compose run --rm migrate
  docker compose run --rm backend create-admin --username admin
  docker compose run --rm backend check-gateway
  docker compose up -d
  ```

- **nginx:** `deploy/gateway-nginx/intocr.conf` is copied to `nginx/locations/intocr.conf`.
  It routes `/intOCR/` to the UI and `/intOCR/api/`, `/healthz`, `/readyz`, `/webhooks/ocr`
  to the backend, never strips the prefix, and publishes no `/metrics`. Change it, then
  `docker exec eblict-gateway-nginx-docker-nginx-1 nginx -t && docker exec eblict-gateway-nginx-docker-nginx-1 nginx -s reload`.
- **Integrators** sign the path including the prefix, e.g. `/intOCR/api/v1/jobs`
  ([machine-api.md](machine-api.md)); the webhook URL to register is
  `https://gateway.bangla.gov.bd/intOCR/webhooks/ocr`.

## Provisioning secrets

Five secrets exist, plus one optional file. **Create them only on the server, in your own terminal. Never paste a
secret into chat, a ticket, or a commit.** `.env` and `secrets/` are git-ignored.

| Secret | File in `secrets/` | Who reads it |
|---|---|---|
| OCR gateway API key | `ocr_gateway_api_key` | backend |
| OCR gateway API secret | `ocr_gateway_api_secret` | backend |
| Optional: Basic auth for a proxy in front of the gateway (`username:password`; empty = off) | `ocr_gateway_basic_auth` | backend |
| Master key (encrypts machine-client secrets) | `app_master_key` | backend |
| Runtime database password | `database_password` | backend, migrate |
| Database owner password | `postgres_password` | db, migrate (**not** the backend) |

```sh
cp .env.example .env && chmod 600 .env     # then edit: PUBLIC_ORIGIN, OCR_PUBLIC_HOST, OCR_TLS_MODE
scripts/init-secrets.sh                    # generates the three random secrets
```

The script lists the two gateway files as `MISSING`. Write them yourself without
echoing them:

```sh
read -rs -p 'Gateway API key: ' v; printf '%s' "$v" > secrets/ocr_gateway_api_key; unset v; echo
read -rs -p 'Gateway API secret: ' v; printf '%s' "$v" > secrets/ocr_gateway_api_secret; unset v; echo
```

`init-secrets.sh` also creates `ocr_gateway_basic_auth` empty, which means off. Fill it
only if a web server in front of the gateway asks for HTTP Basic auth, that is, if
`curl -sI <OCR_GATEWAY_BASE_URL>/` answers `401` with `WWW-Authenticate: Basic`. The
backend then sends `Authorization: Basic` with every signed call:

```sh
read -rs -p 'Gateway user:password: ' v; printf '%s' "$v" > secrets/ocr_gateway_basic_auth; unset v; echo
```

> **Plain HTTP:** an `http://` `OCR_GATEWAY_BASE_URL` (for example an internal gateway
> host) also needs `OCR_GATEWAY_ALLOW_INSECURE=true`. Documents, results, the API key,
> and the Basic auth password then cross the network unencrypted (the API secret itself
> is never sent). Use it only on a network you trust.

`secrets/` is mode 0700 (only you can enter it); the files are 0644 so the non-root user
inside each container can read its bind-mounted copy. **Back up `app_master_key`** in
your secret manager: if it is lost, every machine client's secret becomes unusable and
each client must be rotated.

Do not also put a secret's value in `.env`: the backend refuses to start when both
`NAME` and `NAME_FILE` are set.

## First run

Run these in order from the repository root. Each must succeed before the next.

```sh first-run
docker compose run --rm migrate
docker compose run --rm backend create-admin --username admin
docker compose run --rm backend check-gateway
docker compose up -d
```

1. **migrate** creates the schema and the least-privilege database role.
2. **create-admin** asks for the admin password on the terminal (no echo). For a
   script, `--password-file <path>` reads it from a file instead; a password is never
   accepted on the command line. Running it again for an existing user resets that
   user's password and makes them an active admin.
3. **check-gateway** makes one signed read-only call and prints a single word:
   `OK`, `AUTH`, `NETWORK`, `TLS`, or `HTTP <code>`. If it prints `AUTH`, see
   [Responding to GATEWAY_AUTH_FAILED](#responding-to-gateway_auth_failed).
4. **up** starts everything. Open `PUBLIC_ORIGIN`, sign in as the admin, and submit a
   one-page image.

Anyone can verify the stack end to end with fake credentials and a fake gateway:
`scripts/e2e.sh` (see the README).

## Day to day

- **Health:** `GET /healthz` (process is up) and `GET /readyz` (database reachable)
  return only a status word. `docker compose ps` shows container health.
- **Logs:** `docker compose logs -f backend` — JSON, one line per request, with a
  `request_id` that is also returned to clients in `X-Request-Id`. Secrets, passwords,
  session tokens, signatures, and OCR text are never logged.
- **Metrics:** Prometheus text on the backend's internal port 9090 (`/metrics`), never
  through Caddy. Run your scraper on the `ocr-service_edge` network to reach
  `backend:9090`. Useful series: `http_requests_total`, `jobs_by_status`,
  `gateway_auth_failures_total`, `machine_auth_failures_total{reason}`,
  `webhook_deliveries{status}`.
- **Audit log:** admin screen *Audit log*, filterable by action, actor, and time. Entries
  are append-only; the database role cannot change or delete them. They are purged after
  `AUDIT_RETENTION_DAYS` (365). Jobs and their history are purged after
  `JOB_RETENTION_DAYS` (30); results are never stored here.
- **Limits:** change `OCR_MAX_PAGES`, `OCR_MAX_UPLOAD_BYTES` and the rest in `.env`, then
  `docker compose up -d backend`. The UI reads them at runtime; no rebuild is needed.

## Runbooks

### Rotating the gateway secret

Do this in a quiet period: the gateway accepts one secret at a time, so there is a short
window where calls fail.

1. The gateway administrators issue the new API secret (and key, if it changes).
2. Overwrite `secrets/ocr_gateway_api_secret` (and `ocr_gateway_api_key`) as in
   [Provisioning secrets](#provisioning-secrets).
3. `docker compose up -d --force-recreate backend`
4. `docker compose run --rm backend check-gateway` must print `OK`.

Webhooks are signed with the same secret, so nothing else changes. Jobs that failed
with `GATEWAY_AUTH_FAILED` during the window can be resubmitted.

### Rotating the master key (`APP_MASTER_KEY`)

Use this if the key may have been exposed, or on a schedule. The backend must be stopped
while secrets are re-encrypted, so clients get errors for a few seconds.

```sh rotate-master-key
docker compose stop backend
cp "${OCR_SECRETS_DIR:-./secrets}/app_master_key" "${OCR_SECRETS_DIR:-./secrets}/app_master_key.old"
openssl rand -base64 32 | tr -d '\n' > "${OCR_SECRETS_DIR:-./secrets}/app_master_key"
chmod 644 "${OCR_SECRETS_DIR:-./secrets}/app_master_key"
docker compose run --rm -v "${OCR_SECRETS_DIR:-$PWD/secrets}/app_master_key.old:/run/secrets/app_master_key_old:ro" -e APP_MASTER_KEY_OLD_FILE=/run/secrets/app_master_key_old backend rekey
docker compose up -d backend
```

> **If a step fails, do not repeat the `cp` line.** `app_master_key.old` already holds the
> original key; copying again would overwrite it with the new one and the secrets in the
> database could no longer be decrypted. Fix the problem and run only the remaining lines.

`rekey` decrypts every stored client secret with the old key, re-encrypts it under the
new key, and raises its `key_version`, all in one transaction: either every secret moves
or none does. It is safe to run again. It prints how many secrets it moved. Afterwards:

1. Check that a machine client can still authenticate.
2. Store the new `app_master_key` in your secret manager.
3. Securely delete `secrets/app_master_key.old` (`shred -u`).

### Rotating or revoking a machine client

In the admin screen *API clients*:

- **Rotate secret** issues a new secret, shown once. The old one keeps working for
  `MACHINE_SECRET_ROTATION_GRACE_HOURS` (24) so the integrator can switch over. A second
  rotation retires the previous one immediately.
- **Revoke** stops the client at once; all its requests fail with `401`.
- Edit the IP allowlist or rate limit in the same screen.

If a secret leaked, rotate and tell the integrator, then revoke the old one by rotating
again after they have switched.

### Enabling webhooks

See [Enabling gateway webhooks](#enabling-gateway-webhooks-optional) below.

### Backup, restore, and rollback

What to back up: the database, `secrets/` (above all `app_master_key`), and `.env`.

```sh backup
docker compose exec -T db pg_dump -U ocr_migrator -Fc ocr > ocr-$(date +%F).dump
```

Take a dump **before every upgrade**: migrations only move forward.

To restore into an empty database (stop the backend first):

```sh
docker compose stop backend
docker compose exec -T db pg_restore -U ocr_migrator -d ocr --clean --if-exists --no-owner < ocr-YYYY-MM-DD.dump
docker compose up -d backend
```

To roll back an upgrade: `git checkout <previous tag>`, `docker compose build`, and if
the new version applied a migration, restore the pre-upgrade dump before
`docker compose up -d`. Without a new migration, redeploying the old images is enough.

### Responding to GATEWAY_AUTH_FAILED

The gateway rejected our signed call. The `gateway_auth_failures_total` metric rises and
the backend logs a high-severity line. Work through, in order:

1. **Clock.** `timedatectl` should say `System clock synchronized: yes`. A skew over
   120 seconds is rejected.
2. **Who sent the 401.** `curl -si <OCR_GATEWAY_BASE_URL>/api/ocr/upload -X POST | head -20`.
   A `Basic realm=…` challenge alone does not mean a proxy wants a password:
   - An nginx `auth_basic` proxy answers `401 Unauthorized` with an HTML body. Only then
     put `username:password` in `secrets/ocr_gateway_basic_auth` (see
     [Provisioning secrets](#provisioning-secrets)), or ask the administrators to exempt
     the API.
   - The gateway application itself (Spring Security) answers `401` with no reason
     phrase, `Content-Length: 0`, `X-Frame-Options: DENY` and `X-XSS-Protection: 0`, and
     its default challenge is `Basic realm="Realm"`. That means it rejected the API key
     or signature. The OCR API doc V3.0 uses no Basic auth, so keep the file empty and go
     on with the steps below. `172.22.11.242/dev` answers this way (checked 2026-11-15).
3. **Egress whitelist.** `curl -s https://ifconfig.me` on the host shows the address the
   gateway sees on the internet. For a gateway on the internal network it sees the host's
   internal address instead (`ip -4 route get <gateway IP>` shows it as `src`). Confirm
   with the gateway administrators that it is whitelisted (it may have changed after a
   network change).
4. **Credentials.** Re-check the gateway files in `secrets/` (no stray newline
   issues: trailing newlines are trimmed). Ask the administrators whether the key was
   rotated or disabled.
5. **Signed path.** If `check-gateway` has always printed `AUTH`, try
   `OCR_GATEWAY_SIGN_BASE_PATH=true` in `.env`, then
   `docker compose up -d backend` and `check-gateway` again. This decides whether the
   `/dev` prefix is part of the signed path.

`docker compose run --rm backend check-gateway` separates the causes: `NETWORK` means the
gateway is unreachable (firewall, DNS), `TLS` a certificate problem, `AUTH` the cases above.

### Responding to EXHAUSTED webhook deliveries

Only relevant if webhooks are enabled. `webhook_deliveries{status="EXHAUSTED"}` above
zero, or a *webhook delivery exhausted* warning in the logs, means the gateway gave up
delivering an event. Jobs are not lost, because status polling continues, but they may
finish a little later than the push would have.

1. Open *Webhook deliveries* in the admin screens and read the last response status and
   last error of the exhausted delivery.
2. `404` from our side: webhooks are disabled on the server (`OCR_WEBHOOK_ENABLED`) or
   the proxy is not routing `/webhooks/ocr`.
3. `401`: the secret differs from the gateway's, or the clock is off. See
   `webhook_verification_failures_total{reason}`.
4. Connection or TLS errors: the public URL is unreachable from the gateway.
5. Fix the cause, then ask the gateway administrators to re-deliver the event.

## Enabling gateway webhooks (optional)

By default the service learns about job progress by following the gateway's
status stream and polling its progress endpoint. That is enough for normal use.
Webhooks add a second, push-based signal: the gateway calls this service when a
job changes state. They are **off by default** and the endpoint does not exist
until you enable it.

### Requirements

- A **public HTTPS URL** the gateway can reach. The gateway delivers to public
  addresses over HTTPS only, so the certificate must be valid for the public
  host (`PUBLIC_ORIGIN`). The URL is
  `https://<public-host>/webhooks/ocr`.
- The reverse proxy must forward `/webhooks/ocr` to the backend. The provided
  `deploy/Caddyfile` always routes it; the backend answers `404` while webhooks
  are disabled, so nothing else is exposed:

  ```caddyfile
  handle /webhooks/ocr {
      reverse_proxy backend:8080
  }
  ```

- The gateway signs deliveries with the **same API secret** this service uses for
  its own calls, so there is nothing extra to provision.

### Steps

1. **Register the URL** with the gateway administrators:
   `https://<public-host>/webhooks/ocr`. Ask for the event types to include at
   least the job status events (`OCR_QUEUED`, `OCR_SUCCESS`, failures).
2. **Set the flag** in `.env` and restart the backend:

   ```sh
   OCR_WEBHOOK_ENABLED=true
   ```

   ```sh
   docker compose up -d backend
   ```

3. **Check it works.** Trigger a test delivery from the gateway side, then:
   - the backend log has a `webhook accepted` line with the `event_id`;
   - the admin screen *Webhook deliveries* lists recent deliveries with their
     status, attempt count, last response status, and last error;
   - `/metrics` (internal listener only) shows `webhook_deliveries{status=…}`.

To turn webhooks off, set `OCR_WEBHOOK_ENABLED=false` and restart. Job tracking
carries on unchanged. Deliveries the gateway sends meanwhile get a `404` and
will eventually be marked `EXHAUSTED` there.

### What the service checks

Requests that break these rules are refused before any signature is computed:

| Rule | Response |
|---|---|
| Method must be `POST` | 405 |
| `Content-Type: application/json` | 415 |
| Body at most `OCR_WEBHOOK_MAX_BODY_BYTES` (64 KiB) | 413 |

Then, in order:

1. `X-Timestamp` must be within `OCR_WEBHOOK_TOLERANCE_SECS` (300 s) of the
   server clock, in either direction. Keep the host on NTP.
2. `X-Signature` must equal the lowercase hex HMAC-SHA256, keyed with the gateway
   secret, of `<X-Timestamp>:<raw request body>`. The bytes are used exactly as
   received, so a proxy that re-serializes the JSON breaks verification.
   Failures return `401`.
3. The event is stored once per `eventId` (from the body, else `X-Event-Id`) and
   acknowledged with `200`. Duplicates are acknowledged too and not applied
   again.

A background processor then applies the event to its job, found by
`payload.traceId` (else `payload.taskId`). It uses the event's `occurredAt` to
order updates: an older event never overwrites a newer state, and a finished job
never changes. Events that match no job are recorded as `unmatched` and change
nothing.

> The header names (`X-Timestamp`, `X-Signature`, `X-Event-Id`) and the payload
> fields (`eventId`, `type`, `traceId`, `occurredAt`) follow what the gateway
> documentation implies. The event and header tables were missing from the copy
> we had. Confirm them against a real delivery before relying on webhooks
> (design, Open Question 5).

### Monitoring

- `webhook_deliveries{status="EXHAUSTED"}` and `{status="FAILED"}` come from
  polling the gateway's delivery listing every `OCR_WEBHOOK_DELIVERY_POLL_SECS`
  (300 s). Alert when `EXHAUSTED` is above zero: the gateway gave up on an event.
- Each newly exhausted delivery also logs a warning with its `eventId`.
- `webhook_verification_failures_total{reason}` counts refused deliveries.
  Several `stale_timestamp` entries mean a clock problem; `bad_signature` means a
  wrong secret or a proxy altering the body.
