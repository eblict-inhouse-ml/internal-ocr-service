# Tasks

## 1. Persist the flag on the job

- [x] 1.1 Add the migration from design D4: `backend/migrations/<next timestamp>_job_handwritten.sql`, with `ALTER TABLE jobs ADD COLUMN handwritten boolean NOT NULL DEFAULT false`, and no grant change.
  - Verify `cargo test --test migrations` passes.
  - Verify a migrated dev DB shows the column with default `false`.
- [x] 1.2 Thread the flag through `backend/src/jobs/repo.rs`:
  - add `NewJob.handwritten` and write it in `insert` / `insert_capped`;
  - read it into the job row type and into `Claimed.handwritten`, which the claim query selects;
  - then run `make sqlx-prepare`.
  - Verify a new test in `backend/tests/job_repo.rs`: a job inserted with `true` reads back `true` and is claimed with `handwritten: true`, and a job inserted with `false` reads back `false`.
  - Verify `SQLX_OFFLINE=true cargo build` succeeds.

## 2. Accept the flag on submission

- [x] 2.1 Replace `read_single_file` in `backend/src/jobs/upload.rs` with a reader that returns the file and the flag, following design D2 and D3:
  - at most one `file` and one `isHandWritten` part, in any order;
  - the flag value read with a 16-byte cap and accepted only as exactly `true` or `false`;
  - a missing flag means `false`;
  - any other part → `400 BAD_REQUEST`, with the new shape message;
  - update the module and function doc comments that state the old one-part rule.
  - Verify with `backend/tests/upload.rs` (and the module's unit tests):
    - accepted: `true`, `false`, flag absent, flag before file;
    - rejected with `400`: a duplicate flag, a duplicate file, an unknown `email` part, a flag with no file, the values `True` / `1` / `yes` / empty / ` true`, and a 1 KiB flag value;
    - an oversized file is still `413`.
- [x] 2.2 Pass the parsed flag from `jobs::service::submit` into `NewJob`.
  - Verify in `backend/tests/submit.rs` that a machine submit with `isHandWritten=true` creates a job with `handwritten = true`.
  - Verify that each rejected shape from 2.1 creates no job row, and that the fake gateway recorded zero calls.

## 3. Show the flag in the job view and the API description

- [x] 3.1 Add `is_hand_written: bool` to `JobView` in `backend/src/jobs/view.rs`, mapped from the row (it serializes as `isHandWritten`). Verify:
  - `backend/tests/job_read.rs`: read and list return `isHandWritten: true` for a flagged job and `false` for an unflagged one;
  - a row inserted without a value for the column reads `false`;
  - `backend/tests/job_events.rs`: every SSE event of a flagged job carries `isHandWritten: true`.
- [x] 3.2 In `backend/src/http/v1.rs`, add `isHandWritten` to the `UploadForm` OpenAPI schema (optional string, enum `true` / `false`, default `false`). Then:
  - rewrite the `file` field's comment ("Exactly one part, named `file`");
  - update the submit `400` description to name the new shape rules;
  - check `backend/src/http/openapi_description.md` for the same rule;
  - run `make openapi`.
  - Verify `cargo test --test openapi` passes.
  - Verify `docs/openapi.json` shows `isHandWritten` in both the upload form and `JobView`.

## 4. Send the flag to the gateway

- [x] 4.1 Give `GatewayClient::status_stream` in `backend/src/gateway/mod.rs` a handwritten argument, and append `isHandWritten=true` to the query only when it is true (design D5). Leave `upload`, `progress`, and `download` unchanged.
  - Verify in `backend/tests/gateway.rs`, by the fake's recorded `Call.query`:
    - `projectId=1&isHandWritten=true` for true;
    - `projectId=1` with no `isHandWritten` for false;
    - `isHandWritten=true` alone when there is no `projectId`.
  - Verify the fake still marks the calls `authorized`; the signature ignores the query.
- [x] 4.2 Pass `job.handwritten` from `Claimed` into `status_stream` in `backend/src/jobs/tracker.rs`.
  - Verify in `backend/tests/tracker.rs`: a flagged job's SSE call carries `isHandWritten=true`, and an unflagged job's does not.
  - Verify that no upload, progress, or download call for the flagged job carries `isHandWritten` (submit, force the queued path, then download).
- [x] 4.3 Make the fake gateway's SSE status handler (`backend/fake-gateway/src/lib.rs`) return `400` when `isHandWritten` is present with any value other than `true` (design D7).
  - Verify with a fake-gateway unit test: `true` → stream, `false` → `400`, absent → stream.

## 5. Client documentation

- [x] 5.1 Update `docs/machine-api.md`:
  - the endpoint row for `POST /api/v1/jobs` (one `file` part plus an optional `isHandWritten` part);
  - a "Handwritten documents" section covering:
    - the values `true` / `false`, the default `false`, and the `400` cases;
    - send it as a form part, never as a query parameter, which is ignored;
    - `isHandWritten` in the job JSON;
    - jobs recovered after a service restart are tracked without the flag (design, Risks);
  - the `400 BAD_REQUEST` row in the errors table;
  - an optional `OCR_HANDWRITTEN=true` switch in the Python, Node.js, and curl examples that adds the part;
  - a commented `# OCR_HANDWRITTEN=true` line in `docs/client.env.example`.

  `docs_examples.rs` runs the first fenced block of each language (`python`, `javascript`, `bash`). So the new section must not contain a block with those tags above the Examples section: use `text` or `http` there, or put the section after Examples.
  - Verify `backend/tests/docs_examples.rs` runs the three examples once more with `OCR_HANDWRITTEN=true`, and that each run's fake-gateway SSE call carries `isHandWritten=true`.
- [x] 5.2 Apply the same additions to `handoff-mac/machine-api.md` and `handoff-mac/client.env.example`. The guide already differs from `docs/machine-api.md`, so edit the matching sections; don't overwrite the file.
  - Verify `grep -n isHandWritten` finds the section, the endpoint row, and the errors row in both files.

## 6. Integration check

- [x] 6.1 Clear the `cargo deny` advisories published since the last green gate (added 2026-12-23 at the user's request; none come from this change's code):
  - update `serde_json` (RUSTSEC-2026-0649, 0650, 0659) and `url` (RUSTSEC-2026-0592) in `backend/Cargo.lock`. `url` 2.5.9 needs `form_urlencoded` 1.2.3, so name both in `cargo update`;
  - add a dated, explained `ignore` entry for `chrono`'s unmaintained advisory (RUSTSEC-2026-0543) to `backend/deny.toml`. No release fixes it, and sqlx and utoipa depend on it.
  - The index refresh from `cargo update` then exposed four yanked releases. Bump them to the patch releases that replace them: `serde`, `serde_core`, and `serde_derive` 1.0.229 → 1.0.230, and `pin-project-lite` 0.2.17 → 0.2.19.
  - Verify `scripts/cargo.sh deny check` reports `advisories ok`, and that `Cargo.lock` changed only in the updated crates.
- [x] 6.2 Run `make check` (formatting, clippy with `-D warnings`, backend tests with the fake gateway, `cargo deny`, frontend checks). Verify it passes with no new warnings, and that the web UI's upload still works unchanged in its existing tests (`frontend/components/UploadForm.test.tsx`).

## Workflow follow-up

- Archive `add-secure-ocr-service` before this change, so the main `ocr-jobs` and `ocr-gateway-client` specs get that change's Purpose sections.
- Once the dev gateway (`http://172.22.11.242/dev`) accepts our key, submit one handwritten sample with `isHandWritten=true` and one printed sample. Confirm in the logs or metrics that only the first SSE status call carried the flag. Record what the gateway did with it under design.md Open Question 1, and open a follow-up change if recovered jobs must also send it.
