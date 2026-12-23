# Machine API (`/api/v1`)

For backend systems that submit documents for Bangla OCR. An admin creates a
**machine client** in the web UI and hands you a `client_id` (`oc_…`) and a
**secret**. The secret is shown once; if you lose it, ask for a rotation.
Never put the secret in source control, logs, or a browser.

Every request is signed. There are no bearer tokens and no cookies.

A machine-readable OpenAPI 3.1 description is in [`openapi.json`](openapi.json), generated
from the handlers (`make openapi`). It describes the endpoints, schemas, and errors; the
signing scheme below still has to be implemented by hand.

## Authentication

Send these headers on every request:

| Header | Value |
|---|---|
| `X-Client-Id` | Your `oc_…` client ID |
| `X-Timestamp` | Current Unix time in seconds |
| `X-Nonce` | 16–64 characters from `A-Z a-z 0-9 _ -`, never reused |
| `X-Content-SHA256` | Lowercase hex SHA-256 of the raw request body (of the empty string for a GET) |
| `X-Signature` | Lowercase hex HMAC-SHA256 of the canonical string below, keyed with your secret |

The canonical string has seven lines joined by `\n` (no trailing newline):

```text
v1
{timestamp}
{nonce}
{METHOD}
{path}
{query}
{body sha256}
```

- `METHOD` is upper case.
- `path` is the request path exactly as you send it, for example `/api/v1/jobs/0192…/result`.
  When the service is published under a prefix (for example `https://gateway.bangla.gov.bd/intOCR`),
  the prefix is part of the path: sign `/intOCR/api/v1/jobs/…`. The examples below take it from `OCR_BASE_URL`.
- `query` is the canonical query string, or empty when there is none: decode every
  parameter, sort by name and then value, encode with the RFC 3986 unreserved set
  (`A-Z a-z 0-9 - . _ ~`, everything else as `%XX`), and join with `&`. A `+` is a
  literal plus, not a space. **Send the query in exactly this form** and the
  signature cannot go wrong.
- The body hash in the last line must equal `X-Content-SHA256`.

A request is accepted when the timestamp is within 5 minutes of the server clock
(keep your host on NTP), the nonce was not used before, and the signature matches
the current secret, or the previous secret during a rotation grace period (24 hours
by default).

Every failure returns the same `401 UNAUTHORIZED` body, whatever the reason. If you
get one, check the clock, the secret, and the canonical string, in that order.

### Test vector

Use this to check your implementation. The secret is a dummy.

| | |
|---|---|
| Secret | `dummy-secret-for-docs-only` |
| Timestamp | `1704470400` |
| Nonce | `AbCdEf0123456789` |
| Request | `POST /api/v1/jobs?format=txt&a=1` |
| Body | `{"hello":"world"}` (17 bytes, no trailing newline) |
| Body SHA-256 | `93a23971a914e5eacbf0a8d25154cda309c3c1c72fbb9914d47c60f3cb681588` |
| Canonical query | `a=1&format=txt` |
| Signature | `84fa2236b3bc16f736161e234d7eaaf942b67e5261f62c964a46db2338a120d8` |

## Endpoints

| Method and path | Purpose |
|---|---|
| `POST /api/v1/jobs` | Submit one document. `multipart/form-data` with one part named `file` and, for a handwritten document, one part named `isHandWritten` holding `true` (see [Handwritten documents](#handwritten-documents)). Returns `202 {"id", "status", "pages"}`. |
| `GET /api/v1/jobs?limit=&cursor=` | Your jobs, newest first. `limit` 1–100 (default 20). Pass `nextCursor` back as `cursor`. |
| `GET /api/v1/jobs/{id}` | One job: `status`, `pages`, `isHandWritten`, `progress`, `error`, timestamps. |
| `GET /api/v1/jobs/{id}/events` | Server-Sent Events: the current state, then every change, then the stream closes. |
| `GET /api/v1/jobs/{id}/result?format=txt\|docx` | The OCR result, any number of times, in either format. |

A job's `status` is `submitting`, `processing`, `queued`, `completed`, or `failed`.
`completed` and `failed` are final. While a job is `queued`, `progress` shows
`processedPages` and `totalPages`. A failed job carries `error.code`.

A job you do not own, and one that does not exist, both return `404 JOB_NOT_FOUND`.
Jobs and their history are deleted 30 days after they finish (the operator can change
this); results are not stored by this service.

The signature covers the SSE request like any other GET. Most integrations are
simpler polling `GET /api/v1/jobs/{id}` every few seconds.

## Handwritten documents

For a handwritten document, add a second part to the submission, named
`isHandWritten`, holding the text `true`:

```text
--BOUNDARY
Content-Disposition: form-data; name="file"; filename="letter.pdf"
Content-Type: application/pdf

<the document's bytes>
--BOUNDARY
Content-Disposition: form-data; name="isHandWritten"

true
--BOUNDARY--
```

- Without the part, the document is treated as printed text, the same as `false`.
- The value must be exactly `true` or `false`, in lower case. Anything else (`True`,
  `1`, `yes`, an empty value) is `400 BAD_REQUEST`, as is a second `isHandWritten`
  part or a part with any other name. The parts may come in either order.
- The part is inside the request body, so `X-Content-SHA256` and the signature cover
  it like the file. Nothing else about signing changes.
- Send it as a form part, never as a query parameter: `POST /api/v1/jobs?isHandWritten=true`
  is accepted, but the parameter is ignored and the document is read as printed text.
- Every job shows the flag it was recorded with: `GET /api/v1/jobs/{id}`, the job list,
  and the `/events` stream all include `"isHandWritten": true` or `false`. Check it once
  after submitting.
- A deployment that predates this feature rejects the part with `400 BAD_REQUEST`
  rather than ignoring it.
- The service passes the flag to the OCR gateway when it opens the job's status
  stream right after the upload. If the service restarts while a job is still being
  processed, it follows that job by polling, which does not carry the flag; the job
  still reports `isHandWritten: true`.

## Errors

Every error is JSON: `{"code", "message", "requestId"}` and sometimes `details`.
Quote `requestId` when you report a problem.

| HTTP | `code` | Meaning |
|---|---|---|
| 400 | `BAD_REQUEST` | Malformed request, e.g. no `file` part, an extra or repeated part, an `isHandWritten` value other than `true` or `false`, or a bad cursor |
| 400 | `UNSUPPORTED_FORMAT` | `format` is not `txt` or `docx` |
| 401 | `UNAUTHORIZED` | Authentication failed (any reason) |
| 403 | `FORBIDDEN` | Your address is not in the client's IP allowlist |
| 404 | `JOB_NOT_FOUND` | No such job for you |
| 409 | `JOB_NOT_COMPLETED` | The result was requested before the job completed |
| 410 | `RESULT_UNAVAILABLE` | The OCR gateway no longer holds the result |
| 413 | `PAYLOAD_TOO_LARGE` | The file exceeds the upload limit (`details.maxUploadBytes`) |
| 415 | `UNSUPPORTED_MEDIA_TYPE` | Not a PDF, PNG, JPEG, or TIFF (judged by content, not file name) |
| 422 | `PAGE_LIMIT_EXCEEDED` | Too many pages; `details` has `pages` and `maxPages` |
| 422 | `DOCUMENT_ENCRYPTED` | The PDF needs a password to open |
| 422 | `DOCUMENT_UNREADABLE` | The file is corrupt or its pages cannot be counted |
| 422 | `IMAGE_TOO_LARGE` | The image declares too many pixels |
| 429 | `RATE_LIMITED` | Over your requests-per-minute limit; wait `Retry-After` seconds |
| 429 | `TOO_MANY_ACTIVE_JOBS` | You already have the maximum number of unfinished jobs |
| 502 | `GATEWAY_UNAVAILABLE`, `GATEWAY_AUTH_FAILED`, `GATEWAY_BAD_RESPONSE` | The upstream OCR gateway failed; the job is recorded as `failed` |
| 503 | `BUSY` | The service is at capacity; retry after `Retry-After` seconds |
| 504 | `GATEWAY_UPLOAD_UNCERTAIN` | The upload timed out after sending; it may or may not have been accepted. **Resubmit deliberately**, nothing is retried automatically |

A job that fails later carries `error.code` `GATEWAY_OCR_FAILED` or `GATEWAY_TIMEOUT`.

## Limits

Defaults; your operator may have changed them (the web UI shows the current ones).

- Accepted types: PDF, PNG, JPEG, TIFF. One document per request.
- At most **20 pages** per document (`OCR_MAX_PAGES`) and **25 MiB** per upload.
- At most 5 unfinished jobs per client at a time.
- 60 requests per minute per client, set per client by the admin.
- The service keeps the document only in memory while uploading it; it is never written to disk.

## Examples

Each example reads `OCR_BASE_URL` (for example `https://ocr.example.gov.bd`, or `https://gateway.bangla.gov.bd/intOCR`),
`OCR_CLIENT_ID`, `OCR_CLIENT_SECRET`, and `OCR_FILE` from the environment, submits the
file, waits for the job to finish, and prints the text result. Set `OCR_HANDWRITTEN=true`
as well to submit a handwritten document; its value is sent as the `isHandWritten` part.
They are run by this repository's test suite, so they work as written.

### Python (standard library only)

```python
import hashlib
import hmac
import json
import os
import secrets
import time
import urllib.error
import urllib.parse
import urllib.request

BASE = os.environ["OCR_BASE_URL"].rstrip("/")
PREFIX = urllib.parse.urlsplit(BASE).path  # e.g. "/intOCR": part of the signed path
CLIENT_ID = os.environ["OCR_CLIENT_ID"]
SECRET = os.environ["OCR_CLIENT_SECRET"]


def q(s):
    return urllib.parse.quote(s, safe="-._~")


def call(method, path, params=None, body=b"", content_type=None):
    # Build the query in canonical form: sorted, RFC 3986 encoded.
    query = "&".join(f"{q(k)}={q(v)}" for k, v in sorted((params or {}).items()))
    body_sha = hashlib.sha256(body).hexdigest()
    ts, nonce = str(int(time.time())), secrets.token_urlsafe(16)
    canonical = "\n".join(["v1", ts, nonce, method, PREFIX + path, query, body_sha])
    signature = hmac.new(SECRET.encode(), canonical.encode(), hashlib.sha256).hexdigest()
    headers = {
        "X-Client-Id": CLIENT_ID,
        "X-Timestamp": ts,
        "X-Nonce": nonce,
        "X-Content-SHA256": body_sha,
        "X-Signature": signature,
    }
    if content_type:
        headers["Content-Type"] = content_type
    url = BASE + path + ("?" + query if query else "")
    req = urllib.request.Request(url, data=body or None, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()


def multipart(filename, data, handwritten=None):
    boundary = "----ocr" + secrets.token_hex(12)
    head = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'
        "Content-Type: application/octet-stream\r\n\r\n"
    ).encode()
    body = head + data + b"\r\n"
    if handwritten:  # "true" for a handwritten document
        body += (
            f"--{boundary}\r\n"
            'Content-Disposition: form-data; name="isHandWritten"\r\n\r\n'
            f"{handwritten}\r\n"
        ).encode()
    body += f"--{boundary}--\r\n".encode()
    return body, f"multipart/form-data; boundary={boundary}"


path = os.environ["OCR_FILE"]
with open(path, "rb") as f:
    body, content_type = multipart(
        os.path.basename(path), f.read(), os.environ.get("OCR_HANDWRITTEN")
    )

status, raw = call("POST", "/api/v1/jobs", body=body, content_type=content_type)
if status != 202:
    raise SystemExit(f"submit failed: {status} {raw.decode()}")
job_id = json.loads(raw)["id"]

while True:
    status, raw = call("GET", f"/api/v1/jobs/{job_id}")
    job = json.loads(raw)
    if job["status"] in ("completed", "failed"):
        break
    time.sleep(1)
if job["status"] != "completed":
    raise SystemExit(f"job failed: {job['error']}")

status, raw = call("GET", f"/api/v1/jobs/{job_id}/result", {"format": "txt"})
print("RESULT:", raw.decode("utf-8").strip())
```

### Node.js 18+ (no dependencies)

```javascript
const crypto = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");

const BASE = process.env.OCR_BASE_URL.replace(/\/$/, "");
const PREFIX = new URL(BASE).pathname.replace(/\/$/, ""); // e.g. "/intOCR": part of the signed path
const CLIENT_ID = process.env.OCR_CLIENT_ID;
const SECRET = process.env.OCR_CLIENT_SECRET;

const q = (s) =>
  encodeURIComponent(s).replace(/[!'()*]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase());

async function call(method, urlPath, params = {}, body = Buffer.alloc(0), contentType) {
  // Canonical query: sorted, RFC 3986 encoded.
  const query = Object.entries(params)
    .sort()
    .map(([k, v]) => `${q(k)}=${q(v)}`)
    .join("&");
  const bodySha = crypto.createHash("sha256").update(body).digest("hex");
  const ts = String(Math.floor(Date.now() / 1000));
  const nonce = crypto.randomBytes(16).toString("base64url");
  const canonical = ["v1", ts, nonce, method, PREFIX + urlPath, query, bodySha].join("\n");
  const signature = crypto.createHmac("sha256", SECRET).update(canonical).digest("hex");
  const headers = {
    "X-Client-Id": CLIENT_ID,
    "X-Timestamp": ts,
    "X-Nonce": nonce,
    "X-Content-SHA256": bodySha,
    "X-Signature": signature,
  };
  if (contentType) headers["Content-Type"] = contentType;
  const res = await fetch(BASE + urlPath + (query ? "?" + query : ""), {
    method,
    headers,
    body: body.length ? body : undefined,
  });
  return { status: res.status, text: await res.text() };
}

(async () => {
  const file = process.env.OCR_FILE;
  const handwritten = process.env.OCR_HANDWRITTEN; // "true" for a handwritten document
  const boundary = "----ocr" + crypto.randomBytes(12).toString("hex");
  const head =
    `--${boundary}\r\n` +
    `Content-Disposition: form-data; name="file"; filename="${path.basename(file)}"\r\n` +
    "Content-Type: application/octet-stream\r\n\r\n";
  const flagPart = handwritten
    ? `--${boundary}\r\nContent-Disposition: form-data; name="isHandWritten"\r\n\r\n${handwritten}\r\n`
    : "";
  const body = Buffer.concat([
    Buffer.from(head),
    fs.readFileSync(file),
    Buffer.from(`\r\n${flagPart}--${boundary}--\r\n`),
  ]);

  const submitted = await call("POST", "/api/v1/jobs", {}, body, `multipart/form-data; boundary=${boundary}`);
  if (submitted.status !== 202) throw new Error(`submit failed: ${submitted.status} ${submitted.text}`);
  const id = JSON.parse(submitted.text).id;

  let job;
  do {
    await new Promise((r) => setTimeout(r, 1000));
    job = JSON.parse((await call("GET", `/api/v1/jobs/${id}`)).text);
  } while (!["completed", "failed"].includes(job.status));
  if (job.status !== "completed") throw new Error(`job failed: ${JSON.stringify(job.error)}`);

  const result = await call("GET", `/api/v1/jobs/${id}/result`, { format: "txt" });
  console.log("RESULT:", result.text.trim());
})();
```

### curl and openssl

`curl -F` picks a random multipart boundary, so the body hash cannot be known in
advance. Build the body yourself, hash it, and send exactly those bytes with
`--data-binary`.

```bash
set -euo pipefail
BASE="${OCR_BASE_URL%/}"
PREFIX=$(printf '%s' "$BASE" | sed -E 's#^[a-z]+://[^/]*##')   # e.g. /intOCR: part of the signed path

# api METHOD PATH [QUERY] [BODY_FILE] [CONTENT_TYPE]   (QUERY already canonical)
api() {
  local method=$1 path=$2 query=${3:-} body=${4:-/dev/null} ctype=${5:-}
  local ts nonce sha canonical sig
  ts=$(date +%s)
  nonce=$(openssl rand -hex 16)
  sha=$(openssl dgst -sha256 -hex < "$body" | sed 's/^.* //')
  canonical=$(printf 'v1\n%s\n%s\n%s\n%s\n%s\n%s' "$ts" "$nonce" "$method" "$PREFIX$path" "$query" "$sha")
  sig=$(printf '%s' "$canonical" | openssl dgst -sha256 -hmac "$OCR_CLIENT_SECRET" -hex | sed 's/^.* //')
  local args=(-sS --fail-with-body -X "$method"
    -H "X-Client-Id: $OCR_CLIENT_ID" -H "X-Timestamp: $ts" -H "X-Nonce: $nonce"
    -H "X-Content-SHA256: $sha" -H "X-Signature: $sig")
  if [ -n "$ctype" ]; then args+=(-H "Content-Type: $ctype" --data-binary "@$body"); fi
  curl "${args[@]}" "$BASE$path${query:+?$query}"
}

# Build the multipart body so its hash is known before sending.
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
BOUNDARY="----ocr$(openssl rand -hex 12)"
{
  printf -- '--%s\r\nContent-Disposition: form-data; name="file"; filename="%s"\r\n' "$BOUNDARY" "$(basename "$OCR_FILE")"
  printf 'Content-Type: application/octet-stream\r\n\r\n'
  cat "$OCR_FILE"
  printf '\r\n'
  if [ -n "${OCR_HANDWRITTEN:-}" ]; then   # "true" for a handwritten document
    printf -- '--%s\r\nContent-Disposition: form-data; name="isHandWritten"\r\n\r\n%s\r\n' \
      "$BOUNDARY" "$OCR_HANDWRITTEN"
  fi
  printf -- '--%s--\r\n' "$BOUNDARY"
} > "$TMP/body"

ID=$(api POST /api/v1/jobs "" "$TMP/body" "multipart/form-data; boundary=$BOUNDARY" \
  | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')

until api GET "/api/v1/jobs/$ID" | grep -q '"status":"\(completed\|failed\)"'; do sleep 1; done
api GET "/api/v1/jobs/$ID" | grep -q '"status":"completed"' || { echo "job failed" >&2; exit 1; }

echo "RESULT: $(api GET "/api/v1/jobs/$ID/result" "format=txt")"
```
