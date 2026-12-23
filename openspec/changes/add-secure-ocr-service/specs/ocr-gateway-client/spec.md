# Spec Delta

## Purpose

Defines how the service authenticates to and communicates with the external OCR Gateway (V3.0): request signing, upload, status streaming, progress, download, and webhook-delivery listing, plus how upstream failures are surfaced.

## ADDED Requirements

### Requirement: Signed gateway requests
Every request the service sends to the OCR Gateway SHALL carry `X-API-KEY`, `X-TIMESTAMP` (current Unix time in seconds), and `X-SIGNATURE`. `X-SIGNATURE` is the lowercase hex HMAC-SHA256, keyed with the gateway secret, of `<timestamp>:<HTTP_METHOD>:<request path>`. The signed path SHALL exclude the query string and domain. The service SHALL generate a fresh timestamp and signature for each request, including each retry.

#### Scenario: Signature matches documented vector
- **WHEN** the service signs method `POST`, path `/api/ocr/upload`, and timestamp `1704470400` with a known secret
- **THEN** the signed payload is exactly `1704470400:POST:/api/ocr/upload`
- **AND** the signature is the 64-character lowercase hex HMAC-SHA256 of that payload

#### Scenario: Query string excluded from signature
- **WHEN** the service calls `GET /api/ocr/download/{traceId}?projectId=1&outputFileType=docx&layoutAlgorithm=1`
- **THEN** the signed payload uses `/api/ocr/download/{traceId}` without the query string

#### Scenario: Retry re-signs
- **WHEN** a gateway request is retried after a transient failure
- **THEN** the retried request carries a new timestamp and a newly computed signature

### Requirement: Configurable signed-path base
The service SHALL compute the signed request path from the configured gateway base URL. A configuration switch SHALL decide whether the base URL's path prefix (for example `/dev`) is included in the signed path. The default SHALL exclude it, matching the documented `/api/...` examples.

#### Scenario: Default excludes base prefix
- **WHEN** the base URL is `https://ocr.bangla.gov.bd/dev` and the prefix switch is off
- **THEN** the request is sent to `https://ocr.bangla.gov.bd/dev/api/ocr/upload`
- **AND** the signed path is `/api/ocr/upload`

#### Scenario: Prefix included when configured
- **WHEN** the prefix switch is on
- **THEN** the signed path for the same request is `/dev/api/ocr/upload`

### Requirement: Gateway credentials confined to backend
The gateway API key and secret, and the optional proxy Basic auth credential, SHALL be used only by the backend. They SHALL never appear in responses to any client, in logs, in metrics labels, in error messages, or in the frontend bundle.

#### Scenario: Logged outbound request is redacted
- **WHEN** an outbound gateway request is logged at any level
- **THEN** the `X-API-KEY`, `X-SIGNATURE`, and `Authorization` values are absent or redacted in the log record

### Requirement: Optional Basic auth for a proxy in front of the gateway
When `OCR_GATEWAY_BASIC_AUTH` (or `OCR_GATEWAY_BASIC_AUTH_FILE`) holds `username:password`, every gateway request SHALL also carry `Authorization: Basic <base64(username:password)>`, in addition to the signed headers. When it is unset or empty, no `Authorization` header SHALL be sent. A value that is not one line of `username:password` with both parts non-empty SHALL be a startup error that names the variable and not the value.

#### Scenario: Proxy demands Basic auth
- **WHEN** a web server in front of the gateway answers `401` with `WWW-Authenticate: Basic` and the credential is configured
- **THEN** every call (upload, status stream, progress, download, delivery listing, `check-gateway`) passes it and reaches the gateway signed as usual

#### Scenario: Credential missing or wrong
- **WHEN** the proxy rejects the call
- **THEN** the call fails as `GATEWAY_AUTH_FAILED` and `check-gateway` prints `AUTH`

#### Scenario: Not configured
- **WHEN** the credential is unset or its file is empty
- **THEN** requests carry no `Authorization` header

#### Scenario: Upstream error is not echoed verbatim
- **WHEN** the gateway returns an error body
- **THEN** clients receive a service-defined error code and message, not the raw upstream headers or credentials

### Requirement: Document upload to gateway
The service SHALL upload a validated document to `POST /api/ocr/upload` as `multipart/form-data`. It SHALL record the returned `projectId` and `traceId`, and SHALL send the recorded `projectId` back as the `projectId` query parameter on every status stream, progress, and download call for that job (OCR API doc V3.0 marks it required there). If the response is not 2xx or lacks a `traceId`, the upload SHALL be treated as failed. If it lacks a `projectId`, the later calls SHALL omit the parameter.

#### Scenario: projectId sent back
- **WHEN** the upload returned `projectId` `1` for `traceId` `A6GR70wnjSr3o`
- **THEN** the status stream is `GET /api/sse/status/A6GR70wnjSr3o?projectId=1`, and progress and download calls carry `projectId=1` too

#### Scenario: Successful upload
- **WHEN** the gateway responds `200` with `{"projectId": 1, "traceId": "A6GR70wnjSr3o"}`
- **THEN** the service stores `traceId` `A6GR70wnjSr3o` against the job and the job leaves the submitting state

#### Scenario: Upload missing traceId
- **WHEN** the gateway responds `200` with a body that has no `traceId`
- **THEN** the job is marked failed with error code `GATEWAY_BAD_RESPONSE`

### Requirement: SSE status consumption
After a successful upload, the service SHALL subscribe to `GET /api/sse/status/{traceId}?projectId=<projectId>` and record each status value received. Receiving `OCR_SUCCESS` SHALL mark the job completed. Receiving `QUEUED` SHALL move the job to queued-tracking. A stream that closes without either terminal value SHALL trigger progress polling.

#### Scenario: Direct success path
- **WHEN** the stream emits `OCR_PROCESSING` and then `OCR_SUCCESS`, and then closes
- **THEN** the job records both statuses in order and becomes `completed`

#### Scenario: Queued path
- **WHEN** the stream emits `PDF_PROCESSING` and then `QUEUED`, and then closes
- **THEN** the job becomes `queued` and progress polling begins

#### Scenario: Stream drops early
- **WHEN** the stream disconnects before any terminal status
- **THEN** the service falls back to progress polling for that job

### Requirement: Progress polling
For jobs in queued or unknown state, the service SHALL poll `GET /api/ocr/progress/{traceId}?projectId=<projectId>` at a configurable interval with jitter. It SHALL record `status`, `estimatedTime`, `totalPages`, `processedPages`, `queuedPages`, and `processingPages`. It SHALL stop polling when the job reaches a terminal state or exceeds a configurable maximum tracking duration.

#### Scenario: Progress recorded
- **WHEN** a poll returns `totalPages: 12, processedPages: 5`
- **THEN** the job's progress shows 5 of 12 pages processed

#### Scenario: Tracking timeout
- **WHEN** a job has been tracked for longer than the configured maximum without reaching a terminal state
- **THEN** the job is marked failed with error code `GATEWAY_TIMEOUT`

### Requirement: Result download passthrough
The service SHALL fetch OCR output from `GET /api/ocr/download/{traceId}` in the requested format (`txt` or `docx`) on demand, with the query parameters the OCR API doc V3.0 marks required: `projectId`, `outputFileType` (`txt` or `docx`; the name is configurable), and `layoutAlgorithm` (`1` or `2`, configured by `OCR_GATEWAY_LAYOUT_ALGORITHM`, default `1`; any other value is a startup error). It SHALL reuse the stored `traceId` and SHALL NOT upload or reprocess the document again.

#### Scenario: Documented download parameters
- **WHEN** the owner downloads `txt` for a job whose upload returned `projectId` `1`, with the default configuration
- **THEN** the service calls `GET /api/ocr/download/{traceId}?projectId=1&outputFileType=txt&layoutAlgorithm=1`

#### Scenario: Second format without reprocessing
- **WHEN** a completed job's result was already downloaded as `txt` and the owner requests `docx`
- **THEN** the service calls only the download endpoint with the docx format and makes no upload or SSE call

### Requirement: Bounded timeouts and retries
Every gateway call SHALL have connect and total timeouts. Idempotent calls (status, progress, download, delivery listing) SHALL be retried on connection errors, 5xx, and 429, with capped exponential backoff and jitter. Uploads SHALL NOT be retried automatically after the request body has been sent.

#### Scenario: Transient progress failure
- **WHEN** a progress poll gets a `503`
- **THEN** the service retries with backoff and does not mark the job failed until retries are exhausted

#### Scenario: Upload not replayed
- **WHEN** an upload request times out after the body was sent
- **THEN** the service does not resend the upload, and the job is marked failed with error code `GATEWAY_UPLOAD_UNCERTAIN`

### Requirement: Gateway authentication failure surfacing
If the gateway rejects a request as unauthorized or forbidden (for example a bad signature, a timestamp outside its 120 s window, or a non-whitelisted IP), the service SHALL fail the operation with error code `GATEWAY_AUTH_FAILED`, emit a high-severity log and metric, and not retry the call.

#### Scenario: Clock skew rejection
- **WHEN** the gateway responds `401` to a signed request
- **THEN** the operation fails with `GATEWAY_AUTH_FAILED` and the gateway-auth-failure counter is incremented
