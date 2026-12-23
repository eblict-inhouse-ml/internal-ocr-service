For backend systems that submit documents for Bangla OCR. An admin creates a **machine client** in the web UI and hands you a `client_id` (`oc_…`) and a **secret**. The secret is shown once; never put it in source control, logs, or a browser.

Every request is signed. There are no bearer tokens and no cookies. Send `X-Client-Id`, `X-Timestamp`, `X-Nonce`, `X-Content-SHA256`, and `X-Signature` on every request. OpenAPI cannot express HMAC signing, so these appear as five API-key headers that are all required together; Swagger UI's "Try it out" cannot compute the signature for you.

## Canonical string

`X-Signature` is the lowercase hex HMAC-SHA256, keyed with your secret, of seven lines joined by `\n` (no trailing newline):

```
v1
{timestamp}
{nonce}
{METHOD}
{path}
{query}
{body sha256}
```

- `METHOD` is upper case.
- `path` is the request path exactly as sent, including any deployment prefix (sign `/intOCR/api/v1/jobs/…` when the service is published under `/intOCR`).
- `query` is the canonical query string, or empty: decode every parameter, sort by name and then value, encode with the RFC 3986 unreserved set (`A-Z a-z 0-9 - . _ ~`, everything else as `%XX`), and join with `&`. A `+` is a literal plus. Send the query in exactly this form.
- The body hash must equal `X-Content-SHA256`.

A request is accepted when the timestamp is within 5 minutes of the server clock, the nonce was not used before, and the signature matches the current secret (or the previous one during the 24-hour rotation grace period). Every failure returns the same `401 UNAUTHORIZED` body.

Test vector (dummy secret `dummy-secret-for-docs-only`): `POST /api/v1/jobs?format=txt&a=1`, timestamp `1704470400`, nonce `AbCdEf0123456789`, body `{"hello":"world"}`; canonical query `a=1&format=txt`; signature `84fa2236b3bc16f736161e234d7eaaf942b67e5261f62c964a46db2338a120d8`.

## Limits (defaults)

PDF, PNG, JPEG, or TIFF; one document per request; at most 20 pages and 25 MiB; at most 5 unfinished jobs per client; 60 requests per minute per client. Operators can change these.

See `docs/machine-api.md` for the full guide and runnable examples in Python, Node.js, and curl.
