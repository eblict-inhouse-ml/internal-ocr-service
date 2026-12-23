#!/usr/bin/env python3
"""Try the OCR service: submit a document, wait, and save the text.

  python3 try_ocr.py letter.jpg --handwritten
  python3 try_ocr.py printed.pdf
  python3 try_ocr.py printed.pdf --format docx

On the OCR server itself, add --connect-to 127.0.0.1 (it cannot reach its own
public address).

Needs Python 3.8+ and nothing else. Settings come from the environment, or from
an env file (default: ./client.env, see --env-file):

  OCR_CLIENT_ID=oc_...
  OCR_CLIENT_SECRET=...
  OCR_BASE_URL=https://gateway.bangla.gov.bd/intOCR   (optional; this is the default)

If the ID or secret is missing, the script asks for it. Never put the secret on
the command line.
"""
import argparse
import getpass
import hashlib
import hmac
import json
import os
import secrets
import socket
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

DEFAULT_BASE = "https://gateway.bangla.gov.bd/intOCR"


def load_env_file(path):
    """KEY=value lines; variables already in the environment win."""
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#") and "=" in line:
            key, value = line.split("=", 1)
            os.environ.setdefault(key.strip(), value.strip().strip("\"'"))


def connect_to(host, ip):
    """Reach `host` at `ip`; the TLS certificate is still checked against `host`."""
    real = socket.getaddrinfo
    socket.getaddrinfo = lambda h, *a, **kw: real(ip if h == host else h, *a, **kw)


def check_reachable(base):
    """Fail within seconds, not minutes, when the service cannot be reached."""
    url = urllib.parse.urlsplit(base)
    port = url.port or (443 if url.scheme == "https" else 80)
    try:
        socket.create_connection((url.hostname, port), timeout=10).close()
    except OSError as err:
        sys.exit(
            f"Cannot reach {url.hostname}:{port}: {err}\n"
            "On the OCR server itself, add --connect-to 127.0.0.1"
        )


def quote(s):
    return urllib.parse.quote(s, safe="-._~")


def sign(secret, ts, nonce, method, path, query, body_sha):
    canonical = "\n".join(["v1", ts, nonce, method, path, query, body_sha])
    return hmac.new(secret.encode(), canonical.encode(), hashlib.sha256).hexdigest()


class Client:
    def __init__(self, base, client_id, secret):
        base = base.rstrip("/")
        if base.endswith("/api/v1"):  # accept the URL with or without /api/v1
            base = base[: -len("/api/v1")]
        self.base, self.client_id, self.secret = base, client_id, secret
        self.prefix = urllib.parse.urlsplit(base).path  # "/intOCR" is signed too

    def call(self, method, path, params=None, body=b"", content_type=None):
        query = "&".join(f"{quote(k)}={quote(v)}" for k, v in sorted((params or {}).items()))
        body_sha = hashlib.sha256(body).hexdigest()
        ts, nonce = str(int(time.time())), secrets.token_urlsafe(16)
        headers = {
            "X-Client-Id": self.client_id,
            "X-Timestamp": ts,
            "X-Nonce": nonce,
            "X-Content-SHA256": body_sha,
            "X-Signature": sign(
                self.secret, ts, nonce, method, self.prefix + path, query, body_sha
            ),
        }
        if content_type:
            headers["Content-Type"] = content_type
        url = self.base + path + ("?" + query if query else "")
        req = urllib.request.Request(url, data=body or None, method=method, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=120) as resp:
                return resp.status, resp.read(), resp.headers
        except urllib.error.HTTPError as err:
            return err.code, err.read(), err.headers
        except OSError as err:
            sys.exit(f"Cannot reach {self.base}: {err}")

    def get(self, path, params=None):
        """GET that waits when rate limited or busy (safe to repeat, unlike a submit)."""
        for _ in range(5):
            status, raw, headers = self.call("GET", path, params)
            if status not in (429, 503):
                break
            wait = headers.get("Retry-After", "")
            time.sleep(min(int(wait), 60) if wait.isdigit() else 5)
        if status != 200:
            fail("Request", status, raw)
        return raw


def fail(what, status, raw):
    text = raw.decode("utf-8", "replace")
    try:
        err = json.loads(text)
        text = f"{err['code']}: {err['message']} (requestId {err.get('requestId')})"
        if err.get("details"):
            text += f" details={err['details']}"
    except (ValueError, KeyError, TypeError):
        text = text[:300]
    hint = ""
    if status == 401:
        hint = "\nCheck the client ID, the secret, and this computer's clock."
    sys.exit(f"{what} failed: HTTP {status} {text}{hint}")


def multipart(filename, data, handwritten):
    boundary = "----ocr" + secrets.token_hex(12)
    filename = filename.replace('"', "_").replace("\r", "_").replace("\n", "_")
    body = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'
        "Content-Type: application/octet-stream\r\n\r\n"
    ).encode() + data + b"\r\n"
    if handwritten:
        body += (
            f"--{boundary}\r\n"
            'Content-Disposition: form-data; name="isHandWritten"\r\n\r\n'
            "true\r\n"
        ).encode()
    return body + f"--{boundary}--\r\n".encode(), f"multipart/form-data; boundary={boundary}"


def main():
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("file", type=Path, help="PDF, PNG or JPEG (20 pages, 25 MiB at most)")
    ap.add_argument("--handwritten", action="store_true", help="the document is handwritten")
    ap.add_argument("--format", choices=["txt", "docx"], default="txt")
    ap.add_argument("--out", type=Path, help="where to save the result")
    ap.add_argument("--env-file", type=Path, help="settings file (default: ./client.env)")
    ap.add_argument("--timeout", type=int, default=1800, help="seconds to wait (default 1800)")
    ap.add_argument("--connect-to", metavar="IP", help="connect to this address instead of DNS")
    args = ap.parse_args()

    if not args.file.is_file():
        sys.exit(f"No such file: {args.file}")
    if args.env_file and not args.env_file.is_file():
        sys.exit(f"No such file: {args.env_file}")
    env_file = args.env_file or Path("client.env")
    if env_file.is_file():
        load_env_file(env_file)
    client = Client(
        os.environ.get("OCR_BASE_URL") or DEFAULT_BASE,
        os.environ.get("OCR_CLIENT_ID") or input("Client ID (oc_...): ").strip(),
        os.environ.get("OCR_CLIENT_SECRET") or getpass.getpass("Client secret (hidden): ").strip(),
    )

    if args.connect_to:
        connect_to(urllib.parse.urlsplit(client.base).hostname, args.connect_to)
    check_reachable(client.base)

    kind = "handwritten" if args.handwritten else "printed"
    print(f"Submitting {args.file.name} as {kind} ...")
    body, content_type = multipart(args.file.name, args.file.read_bytes(), args.handwritten)
    started = time.monotonic()
    status, raw, _ = client.call("POST", "/api/v1/jobs", body=body, content_type=content_type)
    if status != 202:
        fail("Submit", status, raw)
    job = json.loads(raw)
    job_id = job["id"]
    print(f"Job {job_id}, {job['pages']} page(s)")

    last = None
    while True:
        job = json.loads(client.get(f"/api/v1/jobs/{job_id}"))
        if job["status"] != last:
            last = job["status"]
            print(f"  {time.monotonic() - started:5.0f}s  {last}")
        if last in ("completed", "failed"):
            break
        if time.monotonic() - started > args.timeout:
            sys.exit(f"Still {last} after {args.timeout}s; gave up waiting for job {job_id}.")
        time.sleep(2)
    print(f"Recorded as handwritten: {job.get('isHandWritten')}")
    if job.get("isHandWritten") is not args.handwritten:
        print("WARNING: the service did not record the flag you sent.", file=sys.stderr)
    if last == "failed":
        sys.exit(f"Job failed: {job.get('error')}")

    result = client.get(f"/api/v1/jobs/{job_id}/result", {"format": args.format})
    # The job ID in the name keeps repeated runs from overwriting each other.
    out = args.out or Path(f"{args.file.stem}-{kind}-{job_id[-8:]}.{args.format}")
    out.write_bytes(result)
    if args.format == "txt":
        print("-" * 60)
        print(result.decode("utf-8", "replace").strip())
        print("-" * 60)
    print(f"Saved to {out}")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit("\nStopped.")
