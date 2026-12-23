# Spec Delta

## Purpose

Defines how backend systems (machine clients) authenticate to the service's machine API: credential issuance and rotation, signed requests with replay protection, IP allowlisting, and per-client rate limits.

## ADDED Requirements

### Requirement: Machine API surface
The service SHALL expose a versioned machine API under `/api/v1`. It covers job submission, job read, job status stream, job listing, and result download. Every endpoint SHALL require machine-client authentication. Session cookies SHALL NOT be accepted on these endpoints.

#### Scenario: Cookie not accepted
- **WHEN** a request to `/api/v1/jobs` carries a valid web session cookie but no machine-client signature
- **THEN** the response is HTTP 401 with error code `UNAUTHORIZED`

### Requirement: Client credential issuance
An admin SHALL be able to create a machine client with a name. The service SHALL generate a client ID and a high-entropy secret (at least 256 bits). The secret SHALL be shown exactly once at creation. The service SHALL store it only in encrypted form.

#### Scenario: Secret shown once
- **WHEN** an admin creates a machine client
- **THEN** the creation response includes the client ID and secret, and any later read of that client returns the client ID and metadata but never the secret

#### Scenario: Secret encrypted at rest
- **WHEN** the database is inspected directly
- **THEN** no machine-client secret is present in plaintext

### Requirement: Signed request authentication
Each machine API request SHALL carry `X-Client-Id`, `X-Timestamp` (Unix seconds), `X-Nonce`, `X-Content-SHA256` (lowercase hex SHA-256 of the raw body), and `X-Signature`. `X-Signature` is the lowercase hex HMAC-SHA256 of the canonical string `v1\n<timestamp>\n<nonce>\n<METHOD>\n<path>\n<sorted query>\n<body sha256>`. The service SHALL verify it with a constant-time comparison.

#### Scenario: Valid signed request
- **WHEN** a client sends a request whose signature matches the canonical string under its active secret
- **THEN** the request is authenticated as that client

#### Scenario: Body tampered
- **WHEN** the body is changed after signing, so the hash no longer matches `X-Content-SHA256` or the signature
- **THEN** the response is HTTP 401 with error code `UNAUTHORIZED`

#### Scenario: Uniform failure response
- **WHEN** authentication fails for any reason (unknown client, bad signature, stale timestamp, reused nonce, revoked client)
- **THEN** the response is the same HTTP 401 `UNAUTHORIZED` body, and the specific reason is recorded only in internal logs

### Requirement: Replay protection
The service SHALL reject a machine request whose `X-Timestamp` differs from server time by more than a configurable window (default 300 s). It SHALL also reject any `X-Nonce` the same client already used within that window.

#### Scenario: Stale timestamp
- **WHEN** a correctly signed request carries a timestamp 10 minutes old
- **THEN** the response is HTTP 401 `UNAUTHORIZED`

#### Scenario: Replayed request
- **WHEN** a captured valid request is resent unchanged within the window
- **THEN** the first request succeeds and the replay is rejected with HTTP 401 `UNAUTHORIZED`

### Requirement: Secret rotation and revocation
An admin SHALL be able to rotate a client's secret, and the previous secret SHALL stay valid for a configurable grace period. An admin SHALL be able to revoke a client, after which all of its requests fail at once.

#### Scenario: Rotation overlap
- **WHEN** an admin rotates a client's secret
- **THEN** requests signed with either the new or the previous secret succeed until the grace period ends, and only the new secret works afterward

#### Scenario: Revocation
- **WHEN** an admin revokes a client
- **THEN** its next request is rejected with HTTP 401 `UNAUTHORIZED`

### Requirement: Per-client IP allowlist
An admin SHALL be able to set an optional list of CIDR ranges for a machine client. When a list is set, requests from addresses outside it SHALL be rejected. The client address SHALL come from forwarding headers only when the immediate peer is a configured trusted proxy.

#### Scenario: Disallowed source address
- **WHEN** a client with allowlist `10.20.0.0/16` sends a valid signed request from `203.0.113.7`
- **THEN** the response is HTTP 403 with error code `FORBIDDEN`

#### Scenario: Spoofed forwarding header
- **WHEN** an untrusted peer sends `X-Forwarded-For: 10.20.1.5`
- **THEN** the service ignores the header and evaluates the allowlist against the peer address

### Requirement: Per-client rate limiting
The service SHALL enforce a configurable request rate limit per machine client. Requests over the limit SHALL receive HTTP 429 with a `Retry-After` header.

#### Scenario: Burst over limit
- **WHEN** a client goes over its configured requests-per-minute
- **THEN** the extra requests receive HTTP 429 with error code `RATE_LIMITED` and a `Retry-After` header

### Requirement: Client usage audit
The service SHALL record an audit entry when a machine client is created, rotated, or revoked, and when it submits or downloads a job. Each entry SHALL hold the client ID, the action, the time, the source address, and the outcome.

#### Scenario: Download audited
- **WHEN** a machine client downloads a result
- **THEN** an audit entry exists with the client ID, action `job.download`, the job ID, and the format
