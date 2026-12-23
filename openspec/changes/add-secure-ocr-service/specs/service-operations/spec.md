# Spec Delta

## Purpose

Defines the operational contract of the service: how configuration and secrets are supplied and protected, how health and telemetry are exposed, what is audited, how errors are presented, and how the system is packaged for deployment.

## ADDED Requirements

### Requirement: Environment-driven configuration with validation
All runtime settings (gateway base URL, limits, timeouts, feature switches, database URL, and similar) SHALL come from environment variables with documented defaults. The service SHALL validate every setting at startup. If a required value is missing or a value is invalid, the service SHALL exit with an error that names the setting and does not print secret values.

#### Scenario: Missing required secret
- **WHEN** the service starts without the gateway secret configured
- **THEN** it exits non-zero with an error naming the missing setting

#### Scenario: Error does not leak value
- **WHEN** a secret setting has an invalid format
- **THEN** the startup error names the setting but does not include its value

### Requirement: Secret sourcing and handling
Each secret setting SHALL be readable either from an environment variable or from a file path given by a `<NAME>_FILE` variable, to support container secret mounts. Secrets SHALL be kept in memory types that do not print their contents through debug or log formatting.

#### Scenario: File-based secret
- **WHEN** `OCR_GATEWAY_API_SECRET_FILE=/run/secrets/ocr_secret` is set and the file holds the secret
- **THEN** the service uses the file's contents, with trailing newline removed, as the gateway secret

#### Scenario: Debug formatting
- **WHEN** the loaded configuration is printed with debug formatting
- **THEN** each secret field shows a redaction marker instead of its value

### Requirement: Secrets never committed
The repository SHALL ship only a `.env.example` with placeholder values. Real `.env` files and secret files SHALL be excluded from version control and container build contexts.

#### Scenario: Ignore rules
- **WHEN** a `.env` file exists in the project root
- **THEN** it is matched by the version-control ignore rules and by the container build ignore rules

### Requirement: Health and readiness endpoints
The service SHALL expose an unauthenticated liveness endpoint that reports only that the process is running. It SHALL also expose a readiness endpoint that reports not-ready when the database cannot be reached. Neither endpoint SHALL disclose versions, configuration, or dependency details.

#### Scenario: Database down
- **WHEN** the database is unreachable
- **THEN** the liveness endpoint returns 200, the readiness endpoint returns 503, and both bodies hold only a status word

### Requirement: Metrics endpoint
The service SHALL expose Prometheus-format metrics on a listener or path that is not reachable through the public reverse proxy. Metrics SHALL include request counts and latencies by route and status, jobs by status, gateway call outcomes and latencies, gateway authentication failures, and webhook verification failures. Metric labels SHALL never contain secrets, user-supplied filenames, or OCR content.

#### Scenario: Not publicly reachable
- **WHEN** an external client requests the metrics path through the public proxy
- **THEN** the response is HTTP 404

### Requirement: Structured, redacted logging
The service SHALL emit structured JSON logs with a request ID on every request. The request ID SHALL also be returned in an `X-Request-Id` response header. Logs SHALL never contain secrets, passwords, session tokens, signature values, document bytes, or OCR text content.

#### Scenario: Request correlation
- **WHEN** a request fails with HTTP 500
- **THEN** the response carries an `X-Request-Id`, and every log line for that request carries the same ID

#### Scenario: OCR content excluded
- **WHEN** a result download is served
- **THEN** no log line contains any of the OCR output text

### Requirement: Uniform error responses
Every API error SHALL return a JSON body with a stable machine-readable `code`, a human-readable `message`, and the `requestId`. Internal errors SHALL return a generic message without stack traces, SQL, upstream bodies, or file paths.

#### Scenario: Internal failure
- **WHEN** an unexpected database error happens while serving a request
- **THEN** the response is HTTP 500 with `code: INTERNAL_ERROR`, a generic message, and the request ID, and no SQL text

### Requirement: Audit trail
The service SHALL keep an append-only audit log of security-relevant actions: authentication events, user and machine-client administration, job submission, and result download. Each entry SHALL hold the actor, the action, the target, the timestamp, the source address, and the outcome. Admins SHALL be able to view the audit log. No API SHALL allow audit entries to be changed or deleted.

#### Scenario: Admin views audit log
- **WHEN** an admin filters the audit log by action `client.revoke`
- **THEN** the matching entries are listed with actor, target, time, and outcome

#### Scenario: Audit retention independent of jobs
- **WHEN** a job is purged by job retention
- **THEN** audit entries that refer to that job remain until the separate audit retention period ends

### Requirement: Request hardening at the edge
The service SHALL apply a global request body size limit, request timeouts, and a cap on concurrent requests. It SHALL also reject requests to unknown routes without revealing the framework in use. The public entry point SHALL serve only HTTPS with HSTS and SHALL redirect HTTP to HTTPS.

#### Scenario: Slow request
- **WHEN** a client keeps a non-streaming request open past the configured request timeout
- **THEN** the service ends it with HTTP 408 or 503 and frees the connection

#### Scenario: Plain HTTP
- **WHEN** a client connects over plain HTTP to the public entry point
- **THEN** it is redirected to HTTPS, and HTTPS responses include `Strict-Transport-Security`

### Requirement: Containerized deployment
The system SHALL be deployable with one compose definition that runs the reverse proxy, backend, frontend, and database. Application containers SHALL run as non-root users with read-only root filesystems where practical. Only the reverse proxy SHALL publish ports to the host network.

#### Scenario: Port exposure
- **WHEN** the compose stack is running
- **THEN** only the reverse proxy's HTTPS (and HTTP-redirect) ports are bound on the host, and the backend, frontend, and database are reachable only on the internal network

#### Scenario: Non-root process
- **WHEN** the backend and frontend containers are inspected
- **THEN** their main processes run under a non-root UID

### Requirement: Database migrations
The service SHALL manage its database schema with versioned migrations, applied by an explicit operator command or an opt-in startup flag. When migrations are pending and automatic migration is disabled, the service SHALL refuse to serve.

#### Scenario: Pending migrations
- **WHEN** the service starts with pending migrations and automatic migration disabled
- **THEN** it exits with an error that says migrations are pending
