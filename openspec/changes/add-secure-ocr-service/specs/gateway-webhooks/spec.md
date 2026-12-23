# Spec Delta

## Purpose

Defines the opt-in receiver for OCR Gateway webhook notifications: when it is reachable, how each delivery is authenticated and deduplicated, how events update jobs, and how failed deliveries are monitored.

## ADDED Requirements

### Requirement: Webhook receiver is opt-in
The webhook endpoint SHALL be active only when enabled by configuration. When it is disabled, the endpoint SHALL respond HTTP 404, and job tracking SHALL rely on SSE and progress polling alone.

#### Scenario: Disabled by default
- **WHEN** the service starts without the webhook-enable setting and a POST reaches the webhook path
- **THEN** the response is HTTP 404 and no event is processed

#### Scenario: Enabled
- **WHEN** webhooks are enabled and a correctly signed event arrives
- **THEN** the response is HTTP 200

### Requirement: Webhook signature verification
The service SHALL verify each delivery by computing the lowercase hex HMAC-SHA256, keyed with the gateway secret, over `<X-Timestamp>:<raw body bytes>`. The raw body SHALL be the bytes as received, before any parsing. The service SHALL compare the result to `X-Signature` in constant time. A missing or mismatched signature SHALL get HTTP 401.

#### Scenario: Valid signature
- **WHEN** a delivery's `X-Signature` equals the HMAC of its timestamp and raw body
- **THEN** the delivery is accepted

#### Scenario: Re-serialized body
- **WHEN** the body is changed in a way that keeps the same JSON meaning but changes the bytes (for example whitespace or key order)
- **THEN** verification fails and the response is HTTP 401

#### Scenario: Missing signature
- **WHEN** a delivery has no `X-Signature` header
- **THEN** the response is HTTP 401

### Requirement: Webhook replay window
The service SHALL reject a delivery whose `X-Timestamp` is more than 300 seconds from server time. The service SHALL apply this check before doing any event processing.

#### Scenario: Old delivery
- **WHEN** a correctly signed delivery carries a timestamp 301 seconds in the past
- **THEN** the response is HTTP 401 and no event is processed

### Requirement: Webhook request limits
The webhook endpoint SHALL accept only `POST` with `Content-Type: application/json` and a body no larger than a configured small limit (default 64 KiB). Requests that break these rules SHALL be rejected before signature computation.

#### Scenario: Oversized webhook body
- **WHEN** a POST to the webhook path carries a 1 MiB body
- **THEN** the response is HTTP 413

### Requirement: Fast acknowledgement
After verifying the signature and recording the event durably, the service SHALL respond with 2xx. Event processing SHALL happen afterward and asynchronously, so the acknowledgement stays well inside the gateway's 10-second limit.

#### Scenario: Ack before processing
- **WHEN** a valid event arrives whose processing needs extra gateway calls
- **THEN** the HTTP 200 is returned once the event is stored, without waiting for those calls

### Requirement: Idempotent event handling
The service SHALL deduplicate deliveries by `eventId` (from the body, or `X-Event-Id`). A duplicate SHALL be acknowledged with 2xx and SHALL NOT be applied again.

#### Scenario: Duplicate delivery
- **WHEN** the same `eventId` is delivered twice
- **THEN** both deliveries receive HTTP 200 and the job is updated only once

### Requirement: Order-independent job updates
Webhook events SHALL update the matching job using the event's `occurredAt`. An event older than the job's latest applied status SHALL NOT overwrite it. A terminal job state SHALL NOT be changed by any later event.

#### Scenario: Out-of-order events
- **WHEN** `OCR_SUCCESS` (occurredAt 10:15:30) is applied and then `OCR_QUEUED` (occurredAt 10:14:00) arrives
- **THEN** the job stays `completed`

#### Scenario: Event for unknown trace
- **WHEN** a verified event refers to a trace that matches no job
- **THEN** it is acknowledged with HTTP 200, recorded as unmatched, and causes no job changes

### Requirement: Delivery status monitoring
When webhooks are enabled, the service SHALL periodically fetch the gateway's webhook delivery listing. It SHALL expose the number of deliveries in `EXHAUSTED` and `FAILED` states as metrics, and SHALL let admins view recent deliveries. Any `EXHAUSTED` delivery SHALL trigger a warning-level log.

#### Scenario: Exhausted delivery detected
- **WHEN** the delivery listing contains a delivery with status `EXHAUSTED`
- **THEN** the exhausted-deliveries metric is above zero and a warning log names its `eventId`

#### Scenario: Admin views deliveries
- **WHEN** an admin opens the webhook deliveries view
- **THEN** recent deliveries are shown with status, attempt count, last response status, and last error
