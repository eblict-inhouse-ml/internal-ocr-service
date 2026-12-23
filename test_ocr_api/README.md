# OCR API V3.0: every signed request gets 401

`ocr_test.py` follows "OCR API Documentation - V3.0" exactly: upload, then SSE
status, progress if queued, then download as txt. It stops at the first step,
the upload, because the server answers **401 with an empty body**.

## Files

| File | What it is |
|---|---|
| `ocr_test.py` | The test. The API key and secret key we were given are at the top. |
| `sample.pdf` | A 1-page text PDF (730 bytes). |
| `run_output.txt` | Output of one run, shown below. |

Run it with `pip install requests && python3 ocr_test.py`.

## Result

- Sent from 172.22.8.105 (`eblict-gateway`) to `http://172.22.11.242/dev` (the doc's `Base_URL`).
- Run at 2026-11-15 19:26:06 UTC, `X-TIMESTAMP: 1794770766`.

```
1. Upload  POST http://172.22.11.242/dev/api/ocr/upload   file=sample.pdf (730 bytes)
   signed payload : 1794770766:POST:/api/ocr/upload
   X-TIMESTAMP    : 1794770766
   X-SIGNATURE    : 45fcadd82abc38560795e56d9ad6701599d7d612849336de7047fdcc17faad5c
   -> HTTP 401
      Server: nginx/1.24.0 (Ubuntu)
      Date: Sun, 15 Nov 2026 19:26:06 GMT
      Content-Length: 0
      WWW-Authenticate: Basic realm="Realm"
      clock difference to server: +1 s (allowed: 120 s)
```

## What we checked

- **Signature.** It follows the doc: `TIMESTAMP:METHOD:URI`, the timestamp in seconds,
  the URI without domain or query, and lowercase hex HMAC-SHA256 keyed with the
  secret key.
- **Clock.** The client clock matches the server's `Date` header within a second.
- **Variants.** All of these also return 401: signing with `/dev` in the URI, with
  the query string included, with key and secret swapped, with the secret
  base64-decoded, and with the timestamp in milliseconds.
- **Comparison.** Our key gives the same empty 401 as a made-up key or no headers at
  all. So the response does not say which check failed.

## Questions for the OCR team

1. Is this API key registered and active on the dev server at `172.22.11.242`?
2. What does your server log show for the request above (`X-TIMESTAMP: 1794770766`,
   from 172.22.8.105)?
3. If something is missing on our side, what is it?
