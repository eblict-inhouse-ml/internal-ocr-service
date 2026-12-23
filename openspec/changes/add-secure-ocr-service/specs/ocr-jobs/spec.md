# Spec Delta

## Purpose

Defines the OCR job as the unit of work both the machine API and the web UI use: what documents are accepted, how a job is created, tracked, and owned, how results are retrieved, and how long job data is kept.

## ADDED Requirements

### Requirement: Configurable maximum page count
The service SHALL reject any document whose page count is greater than `OCR_MAX_PAGES`. The value SHALL be read from the environment at startup, default to `20`, and be a positive integer. A missing value SHALL use the default. An invalid value (non-integer, zero, or negative) SHALL stop the service from starting.

#### Scenario: Default limit
- **WHEN** `OCR_MAX_PAGES` is unset and a 20-page PDF is submitted
- **THEN** the job is accepted

#### Scenario: Over default limit
- **WHEN** `OCR_MAX_PAGES` is unset and a 21-page PDF is submitted
- **THEN** the request is rejected with HTTP 422 and error code `PAGE_LIMIT_EXCEEDED`, the body reports `maxPages: 20` and `pages: 21`, and nothing is sent to the gateway

#### Scenario: Limit changed via environment
- **WHEN** the service starts with `OCR_MAX_PAGES=5` and a 6-page PDF is submitted
- **THEN** the request is rejected with `PAGE_LIMIT_EXCEEDED` and `maxPages: 5`

#### Scenario: Invalid configuration
- **WHEN** the service starts with `OCR_MAX_PAGES=0` or `OCR_MAX_PAGES=abc`
- **THEN** the service exits at startup with a configuration error naming `OCR_MAX_PAGES`

### Requirement: Page counting rules
The service SHALL count pages on the server from the document content. A PDF counts its pages. A TIFF counts its image directories (frames). A PNG or JPEG counts as one page. A document whose pages cannot be counted SHALL be rejected rather than passed through. A PDF that cannot be opened without a password SHALL be rejected as encrypted. A PDF that opens without a password SHALL be accepted even if it has an owner password or permission restrictions (for example, printing or copying blocked).

#### Scenario: Multi-page TIFF
- **WHEN** a TIFF with 3 frames is submitted under a limit of 20
- **THEN** the job is accepted with a recorded page count of 3

#### Scenario: Unparseable PDF
- **WHEN** a file with PDF magic bytes but a corrupt structure is submitted
- **THEN** the request is rejected with HTTP 422 and error code `DOCUMENT_UNREADABLE`

#### Scenario: Password-to-open PDF
- **WHEN** a PDF that requires a password to open is submitted
- **THEN** the request is rejected with HTTP 422 and error code `DOCUMENT_ENCRYPTED`

#### Scenario: Permission-restricted PDF
- **WHEN** a PDF that opens without a password but blocks printing or copying is submitted
- **THEN** the job is accepted with its recorded page count

### Requirement: Accepted document types
The service SHALL accept only PDF, PNG, JPEG, and TIFF. It SHALL determine the type from the file's leading magic bytes, not from the filename extension or the client-declared content type.

#### Scenario: Disguised executable
- **WHEN** a file named `scan.pdf` whose content is not a PDF, PNG, JPEG, or TIFF is submitted
- **THEN** the request is rejected with HTTP 415 and error code `UNSUPPORTED_MEDIA_TYPE`

#### Scenario: Extension mismatch but valid content
- **WHEN** a valid PNG named `scan.jpg` is submitted
- **THEN** the job is accepted and the recorded type is PNG

### Requirement: Configurable maximum upload size
The service SHALL reject uploads larger than `OCR_MAX_UPLOAD_BYTES` (default 26214400, which is 25 MiB) before buffering the whole body. Image inputs SHALL also be rejected if their declared pixel dimensions exceed a configured maximum, to prevent decompression bombs.

#### Scenario: Oversized upload
- **WHEN** a 30 MiB file is submitted with the default limit
- **THEN** the request is rejected with HTTP 413 and error code `PAYLOAD_TOO_LARGE`

#### Scenario: Pixel bomb
- **WHEN** a small PNG declares dimensions of 100000×100000
- **THEN** the request is rejected with HTTP 422 and error code `IMAGE_TOO_LARGE`

### Requirement: Job creation
On a valid submission, the service SHALL create a job owned by the authenticated principal (a user or a machine client), upload the document to the gateway, and return the job's opaque identifier, status, and page count. The service SHALL NOT keep the document bytes after the upload attempt.

#### Scenario: Successful submission
- **WHEN** an authenticated principal submits a valid 4-page PDF
- **THEN** the response is HTTP 202 with a job `id`, `status` of `processing`, and `pages: 4`

#### Scenario: Gateway unavailable at submission
- **WHEN** the gateway upload fails with a connection error
- **THEN** the response is HTTP 502 with error code `GATEWAY_UNAVAILABLE`, and the job is recorded as `failed`

#### Scenario: Document not retained
- **WHEN** a job has been submitted, whether it succeeded or failed
- **THEN** no copy of the uploaded document exists in the database or on the service's disk

### Requirement: Job status model
Each job SHALL expose one of these statuses: `submitting`, `processing`, `queued`, `completed`, or `failed`. It SHALL also expose its timestamps, page count, latest progress (if known), and an error code and message when failed. `completed` and `failed` are terminal and SHALL NOT change afterward.

#### Scenario: Terminal state is final
- **WHEN** a job is `completed` and a late or duplicate status update for it arrives
- **THEN** the job remains `completed`

#### Scenario: Progress visible while queued
- **WHEN** a queued job's latest progress reports 3 of 10 pages processed
- **THEN** reading the job returns `status: queued` and progress `processedPages: 3, totalPages: 10`

### Requirement: Live job status stream
The service SHALL provide a Server-Sent Events stream per job. The stream SHALL emit the current state on connect, then each status or progress change, and SHALL close after a terminal state. It SHALL send keep-alive comments at a fixed interval.

#### Scenario: Subscribe mid-flight
- **WHEN** a client connects to the stream of a job already in `processing`
- **THEN** the first event carries `status: processing`, and later events follow until `completed` or `failed`, after which the stream closes

#### Scenario: Subscribe after completion
- **WHEN** a client connects to the stream of a completed job
- **THEN** the stream emits one `completed` event and closes

### Requirement: Job ownership isolation
A principal SHALL be able to read, stream, and download only jobs it owns. Users with the `admin` role SHALL be able to list all jobs' metadata. A request for a job the principal does not own SHALL respond as if the job does not exist. Upstream `traceId` values SHALL NOT be exposed to clients.

#### Scenario: Cross-tenant access attempt
- **WHEN** machine client A requests a job owned by user B
- **THEN** the response is HTTP 404 with error code `JOB_NOT_FOUND`

#### Scenario: traceId hidden
- **WHEN** any client reads a job
- **THEN** the response has no `traceId` or `projectId` field

### Requirement: Result download in multiple formats
For a `completed` job, the owner SHALL be able to download the result as `txt` (UTF-8 text) or `docx`, any number of times, without reprocessing. A download request for a job that is not completed SHALL be rejected.

#### Scenario: Download txt
- **WHEN** the owner requests format `txt` for a completed job
- **THEN** the response is `text/plain; charset=utf-8` with `Content-Disposition: attachment`

#### Scenario: Download docx after txt
- **WHEN** the owner requests format `docx` for the same job afterward
- **THEN** the response is the docx media type, and no new gateway upload happens

#### Scenario: Not ready
- **WHEN** the owner requests a download for a job in `processing`
- **THEN** the response is HTTP 409 with error code `JOB_NOT_COMPLETED`

#### Scenario: Unsupported format
- **WHEN** the owner requests format `pdf`
- **THEN** the response is HTTP 400 with error code `UNSUPPORTED_FORMAT`

### Requirement: Job listing
The service SHALL let a principal list its own jobs, newest first, with cursor pagination and a server-capped page size.

#### Scenario: Paginated list
- **WHEN** a user with 45 jobs requests their list with page size 20
- **THEN** the response holds 20 jobs and a cursor for the next page

### Requirement: Active job concurrency limit
The service SHALL cap how many non-terminal jobs a single principal can have at once, using a configurable limit. A submission over the cap SHALL be rejected without contacting the gateway.

#### Scenario: Too many active jobs
- **WHEN** a principal already has the configured maximum of active jobs and submits another
- **THEN** the response is HTTP 429 with error code `TOO_MANY_ACTIVE_JOBS`

### Requirement: Job tracking survives restarts
Jobs in `processing` or `queued` SHALL keep being tracked after a service restart. When several service instances run, each active job SHALL be tracked by exactly one instance at a time.

#### Scenario: Restart during processing
- **WHEN** the service restarts while a job is `processing`
- **THEN** after startup the job is tracked again through progress polling until it reaches a terminal state

### Requirement: Job data retention
The service SHALL delete job records older than a configurable retention period (default 30 days). The deletion SHALL include their status history, and SHALL be done by a periodic background task.

#### Scenario: Expired job purged
- **WHEN** a job finished 31 days ago and the retention is 30 days
- **THEN** after the next cleanup run the job no longer exists and its endpoints return `JOB_NOT_FOUND`
