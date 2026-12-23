# Proposal

## Why

The OCR gateway (API doc V3.0) takes an optional `isHandWritten` query parameter on `GET /api/sse/status/{traceId}`. intOCR never sends it and gives clients no way to ask for it. A client with handwritten documents gets them processed exactly like printed ones.

## What Changes

- `POST /api/v1/jobs` accepts an optional second multipart part, `isHandWritten`, with the value `true` or `false`.
  - If the part is missing, the job is treated as `false`, which is today's behavior.
  - A missing `file` part, a second `file`, a second `isHandWritten`, any other part, or a value other than `true`/`false` → `400 BAD_REQUEST`.
  - The submission must still hold exactly one `file` part.
- The flag is stored on the job for its whole life (a new `jobs` column; the migration is forward-only).
- When a job's flag is `true`, every upstream `GET /api/sse/status/{traceId}` call the service makes for that job carries `isHandWritten=true` next to `projectId`.
  - When the flag is `false`, the parameter is left out, so the upstream request is byte-for-byte what it is today.
  - The upload, progress, and download calls do not change. The doc lists the flag only on SSE status.
- The job view (`GET /api/v1/jobs/{id}`, the list, and `/events`) gains `isHandWritten: boolean`. A client can check that the flag was recorded instead of trusting that it took effect.
- The client guide (`docs/machine-api.md` and its copy in `handoff-mac/`) and `docs/openapi.json` describe the new part.
- **Compatibility**:
  - Existing clients that send only `file` see no change, apart from the extra `isHandWritten: false` field in job JSON.
  - A client sending the new part to a server without this change gets `400 BAD_REQUEST`, not silent printed-text OCR. That is the intended safe failure.
- Out of scope:
  - a handwritten toggle in the web UI;
  - sending the flag on upload, progress, or download;
  - opening the SSE stream for recovered jobs (see design, Open Questions).

## Capabilities

### New Capabilities

None.

### Modified Capabilities

Both capabilities are defined by the in-progress change `add-secure-ocr-service`, which is not archived yet, so `openspec/specs/` is still empty. The deltas here only add requirements and change none of its own. Archive `add-secure-ocr-service` first, so the main specs get its Purpose sections and not a placeholder.

- `ocr-jobs`:
  - job submission accepts an optional `isHandWritten` multipart part, defaulting to `false`, with strict value checking;
  - the flag is stored on the job and shown in the job view.
- `ocr-gateway-client`: the SSE status subscription carries `isHandWritten=true` for jobs that have the flag, and leaves the parameter out otherwise.

## Impact

- **Backend**:
  - `backend/src/jobs/upload.rs` (multipart intake: one `file` plus an optional `isHandWritten`);
  - `backend/src/jobs/service.rs` and `backend/src/jobs/repo.rs` (`NewJob`, insert, `Claimed`, row mapping);
  - `backend/src/jobs/view.rs` (`JobView`);
  - `backend/src/gateway/mod.rs` (`status_stream` query);
  - `backend/src/jobs/tracker.rs` (passes the flag);
  - `backend/src/http/v1.rs` (`UploadForm` OpenAPI schema).
- **Database**: new migration adding `jobs.handwritten boolean NOT NULL DEFAULT false`.
- **Test double**: `backend/fake-gateway` already records each call's query string. The tests assert on it.
- **Tests**:
  - `backend/tests/upload.rs`, `submit.rs`, `api_v1.rs`, `tracker.rs`, `gateway.rs`, `job_read.rs`;
  - `openapi.rs` (the regenerated `docs/openapi.json` must match).
- **Docs**: `docs/machine-api.md`, `handoff-mac/machine-api.md`, `docs/openapi.json` (`make openapi`).
- **Dependencies** (added during apply, 2026-12-23, so the `cargo deny` gate passes again; none caused by this change):
  - patch-level lockfile updates for `serde_json`, `url`/`form_urlencoded`, `serde`/`serde_core`/`serde_derive`, and `pin-project-lite`;
  - a dated `deny.toml` exception for `chrono`'s unmaintained advisory.
- **Web UI**: no code change. It shares the submit parser, so the web upload route also accepts the part, but the UI never sends it.
- **Upstream**: untested. The dev gateway still answers 401 to our key, so the meaning and effect of `isHandWritten=true` cannot be checked yet.
