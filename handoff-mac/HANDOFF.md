# Handoff: verifying the OCR machine API from the Mac

## What you were missing
- Signing algorithm, headers, test vector, endpoints, request/response shapes: `machine-api.md` (this folder).
  It has working Python, Node and curl examples. `operations.md` is not the right doc.
- `client.env.example` shows the .env layout. Fill in the real values from your own .env.
  Never paste the secret into chat or tickets.

## Order of work
1. Implement signing and check it against the test vector in `machine-api.md` (section "Test vector").
   Expected signature: 84fa2236b3bc16f736161e234d7eaaf942b67e5261f62c964a46db2338a120d8
   This needs no network. Do it first.
2. Check OCR_BASE_URL: it must include the `/intOCR` prefix, e.g. https://gateway.bangla.gov.bd/intOCR/api/v1.
   The prefix is part of the signed path (sign `/intOCR/api/v1/...`).
3. Reachability: the earlier 15s timeouts on /api/v1/jobs and /healthz mean the TCP/HTTP request never got an answer.
   The gateway only accepts whitelisted source IPs, so get on the VPN/internal network, or ask the admin to add the
   Mac's egress IP to the client's allowlist. Note: an IP-allowlist rejection by the service is `403 FORBIDDEN`;
   a timeout points to the network/gateway layer before the service.
4. Once reachable, run: POST /jobs (small PDF) -> poll GET /jobs/{id} -> GET /jobs/{id}/result?format=txt.

## Reading failures
- 401 UNAUTHORIZED is identical for every cause. Check in order: clock (NTP, within 5 min), secret, canonical string.
- Quote `requestId` from any error body when reporting.
- Unauthenticated GETs are not a useful health check: expect 401, so a timeout vs 401 is the signal.

## Limits
PDF/PNG/JPEG/TIFF, max 20 pages, 25 MiB, 5 unfinished jobs, 60 req/min.
