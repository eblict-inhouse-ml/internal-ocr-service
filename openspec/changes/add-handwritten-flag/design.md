# Design

## Context

See proposal.md (Why) for the motivation and specs/ for the required behavior. The code facts that shape the approach:

- **Submit path.** `POST /api/v1/jobs` and the web upload route both call `jobs::service::submit`, which calls `upload::read_single_file`. That function rejects any part not named `file` (`backend/src/jobs/upload.rs:59`), so today the second part fails with `400`.
- **Signing.** Machine-client signing hashes the raw body (`X-Content-SHA256`). A new body part is therefore signed automatically; the signing scheme does not change.
- **Two upstream paths.** The background tracker opens the upstream SSE stream through `GatewayClient::status_stream(trace_id, project_id)`. The query is built by `project_query` (`backend/src/gateway/mod.rs:431-443`, `:643`).
  - A job claimed after a restart, or after a crashed lease holder (`Claimed.recovered`), skips SSE and goes straight to progress polling (`backend/src/jobs/tracker.rs:326`).
  - If the SSE call fails to open, the tracker also falls back to polling.
- **Gateway signature.** The upstream signature covers `timestamp:METHOD:path` without the query, so an extra query parameter does not affect gateway signing.
- **Queries.** `jobs` rows are read and written with `sqlx` compile-time macros. Any query change needs `make sqlx-prepare` to refresh `backend/.sqlx`.
- **Migrations.** The service refuses to serve with pending migrations (`backend/tests/migrations.rs`). `ocr_app` has table-level grants on `jobs`, so a new column needs no grant change.
- **Upstream unknowns.** We know only the parameter's name and that it is optional on SSE status. We don't know what it does upstream, and the dev gateway still rejects our key, so its effect can't be observed.

## Goals / Non-Goals

**Goals:**
- One explicit, persisted per-job flag. The submit body sets it, and the tracker reads it when it talks to the gateway.
- Clients that don't send the flag get exactly today's upstream requests.
- Every misuse fails loudly (`400`): a wrong value, a duplicate part, an unknown part.

**Non-Goals:**
- Changing the tracker's recovery strategy. Recovered jobs still poll and never open SSE.
- A web UI control. The web route accepts the part only because it shares the parser.
- Any new error code. Shape errors stay `BAD_REQUEST` with a clearer message.

## Decisions

### D1. A multipart part, not a query parameter

**Choice.** The flag travels as a second multipart part named `isHandWritten`.

**Why.**
- **Safer failure on old servers.** A server without this change rejects the part with `400`. It does not silently ignore it.
- **No silent drop on this server either.** `submit` has no query extractor, so `POST /api/v1/jobs?isHandWritten=true` would be signed, accepted, and the flag dropped.

**Alternatives considered:**
- A query parameter: rejected for the silent-drop reason above.
- A per-client default set by the admin: rejected. It can't mix printed and handwritten documents under one client, and it hides the choice from the caller.

**Name.** The part is named `isHandWritten`, the same as the upstream parameter, so one name runs from the client through to the gateway.

### D2. Strict values: exactly `true` or `false`

**Choice.** Only the lowercase strings `true` and `false` are accepted. Anything else is `400 BAD_REQUEST`, including `True`, `1`, `yes`, an empty value, or surrounding whitespace.

**Why.** Being lenient would make `False`, `0`, or `off` ambiguous. Python's `str(True)` is `True`, so client authors need a clear message, not a guess.

**Shape of the field.**
- The part's value is read with a small cap (16 bytes). A longer value is rejected without being buffered.
- A filename or content type on the flag part is ignored. Only the value counts.

**Alternative considered:** case-insensitive parsing. Rejected: it loosens the contract and can't be tightened later without breaking clients.

### D3. Parser returns the file and the flag; parts in any order

**Choice.** `read_single_file` becomes a reader that returns the file and an optional flag. It walks every part:
- `file` at most once, read with the existing size cap;
- `isHandWritten` at most once, read with the 16-byte cap;
- any other part → `400`.

After the walk, a missing `file` → `400`. A missing flag means `false`.

**Why any order.** Clients' multipart libraries don't promise part order (for example, Python `requests` with `files=` plus `data=`).

**Cost of a late flag.** If the flag part comes after a large file, the file is already buffered by the time the flag is checked. That is the same memory bound as today: one file within `OCR_MAX_UPLOAD_BYTES`.

**Rejected before a job exists.** Validation still runs before any job row exists, so a rejected body creates no job and makes no gateway call.

**Error message.** The shape message changes to: `The upload must contain one part named "file" and, optionally, one part named "isHandWritten" with the value true or false.`

### D4. Persist on the job: `jobs.handwritten boolean NOT NULL DEFAULT false`

**Choice.** A new forward-only migration (`backend/migrations/2026122x000001_job_handwritten.sql`) adds the column.

**Carried through.** `NewJob` carries the flag into `insert_capped`. `Claimed` and the job row type read it back.

**Why persist instead of passing it in memory.**
- The tracker runs separately from the submit request, possibly on another instance after a lease handover.
- The job view must show the flag.

**Existing rows.** The `DEFAULT false` gives existing rows the right value. No backfill is needed.

**Naming.** The column is `handwritten`, following the snake_case convention; the API name stays `isHandWritten`.

### D5. Gateway client: add the parameter only when true

**Choice.** `status_stream` takes the job's flag and appends `("isHandWritten", "true")` to the `projectId` query only when the flag is set.

**Why only when true.** Leaving the parameter out for printed jobs keeps their upstream request identical to today. That avoids any risk from an upstream that treats an explicit `false` differently from a missing parameter.

**Other calls.** `progress` and `download` are untouched. The doc doesn't list the flag there, and sending unknown parameters to a gateway we can't test is a risk with no benefit.

### D6. Job view field `isHandWritten`

**Choice.** `JobView` gains `is_hand_written: bool`, serialized as `isHandWritten` by the existing camelCase rename.

**Where it shows.** Because read, list, and SSE events all serialize `JobView`, they get the field from one change. The web UI gets it too and ignores it.

**Why.** It lets a client confirm the flag was recorded, which is the server-side counterpart to the loud failure in D1.

### D7. Fake gateway and tests

**Fake gateway.** `backend/fake-gateway` already records every call's raw query string (`Call.query`), so the tests assert against it with no new fake behavior.

**Fake check.** The fake's SSE status handler also rejects (`400`) an `isHandWritten` value other than `true`, which catches an encoding regression on our side. The fake's other behavior is unchanged.

**Doc examples.** The runnable Python, Node.js, and curl examples in `docs/machine-api.md` gain an optional `OCR_HANDWRITTEN=true` environment switch that adds the part. `backend/tests/docs_examples.rs` runs them once more with it set, so the documented request shape stays tested.

## Risks / Trade-offs

- **[Upstream semantics unknown]** We don't know whether `isHandWritten=true` on the status stream changes which OCR model processes the document, or whether processing even starts at that call.
  → We send it exactly as the doc describes and expose the recorded flag. When the gateway is reachable, the operator checks it once with a handwritten sample (tasks.md, Workflow follow-up).

- **[Recovered and SSE-failed jobs never send the flag]** These jobs skip SSE: a restart mid-processing, a lease takeover, or an SSE open failure. Progress polling carries no flag.
  → Accepted for this change. It is listed under Open Questions and in the client docs. If upstream processing depends on the flag, a follow-up change makes the tracker open SSE for handwritten jobs on recovery.

- **[Contract text changes]** The "exactly one part" wording in the docs and the 400 message changes. Clients that parse the message text are unaffected in practice; clients should rely on `code`.
  → The `code` stays `BAD_REQUEST`.

- **[Web route accepts the part]** A crafted browser request could set the flag. This is harmless: the user owns that job, and the flag only changes an upstream hint.
  → Documented; no UI exposure.

- **[sqlx offline cache drift]** Query changes without `make sqlx-prepare` break the `SQLX_OFFLINE` build.
  → An explicit task, plus the `make check` gate.

## Migration Plan

1. Deploy the new image.
   - With auto-migrate on, the migration runs at startup.
   - Otherwise, run `docker compose run --rm migrate` first. The service refuses to serve with a pending migration.
2. The change is additive. Old jobs read as `isHandWritten: false`. In-flight jobs keep being tracked without the flag.
3. Send the updated `docs/machine-api.md` (and `handoff-mac/machine-api.md`) to client teams.
4. **Rollback.**
   - Redeploy the previous image with `DB_AUTO_MIGRATE=false`, and don't run its `migrate` container.
     - The old binary's startup check only logs a warning for a migration it doesn't know (`backend/src/db.rs`, `migration_status`), and its queries name their columns, so the extra column is ignored.
     - With `DB_AUTO_MIGRATE=true`, or through `ocr-backend migrate`, sqlx's `Migrator::run` fails on the unknown version and the old image won't start.
     - To also remove the schema change, restore the `pg_dump` taken before the migration, as for any migration in this project.
   - Clients that started sending the part get `400` until the new image returns. That is the intended safe failure.
   - Drop the column only with a later forward migration, if ever.

## Open Questions

These don't change the specs, the approach, or the tasks of this change.

1. **What does `isHandWritten=true` actually change upstream?** In particular, does it affect processing, and does it need to be present on the first SSE call? The answer decides whether a follow-up change must open SSE for recovered handwritten jobs. Source: the V3.0 doc's parameter table for `GET /api/sse/status/{traceId}`, or the gateway team.
2. **Do the gateway's progress or download endpoints accept or need the flag?** The doc lists it only on SSE status. If they do, that is a follow-up.
