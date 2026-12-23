#!/usr/bin/env python3
"""
OCR API V3.0 test: upload a PDF and get the OCR text back.

Follows "OCR API Documentation - V3.0" step by step:
  1. POST /api/ocr/upload              -> projectId, traceId
  2. GET  /api/sse/status/{traceId}    -> OCR_SUCCESS (or QUEUED)
  3. GET  /api/ocr/progress/{traceId}  -> only if QUEUED, poll until OCR_SUCCESS
  4. GET  /api/ocr/download/{traceId}  -> the OCR text (outputFileType=txt)

Every call carries X-API-KEY, X-TIMESTAMP and X-SIGNATURE, where
X-SIGNATURE = lowercase hex HMAC-SHA256(SECRET_KEY, "<timestamp>:<METHOD>:<URI>")
and URI is the path without the domain and without query parameters.

Run:  pip install requests && python3 ocr_test.py [file.pdf]
"""
import hashlib
import hmac
import sys
import time
from email.utils import parsedate_to_datetime
from pathlib import Path

import requests

# ---- Configuration -----------------------------------------------------------
BASE_URL = "http://172.22.11.242/dev"  # Base_URL from the doc (development)
API_KEY = "eblict-internal"
SECRET_KEY = "12lbdwgiaz18aVFsIxuw0m557uTBIzQrqvmKpIjhpvE"
PDF_PATH = Path(__file__).with_name("sample.pdf")
OUTPUT_FILE_TYPE = "txt"  # txt or docx
LAYOUT_ALGORITHM = 1  # 1 or 2
# ------------------------------------------------------------------------------


def signed_headers(method: str, uri: str) -> dict:
    """The three auth headers for one request (URI = path only, no query)."""
    timestamp = str(int(time.time()))  # seconds, not milliseconds
    payload = f"{timestamp}:{method}:{uri}"
    signature = hmac.new(
        SECRET_KEY.encode("utf-8"), payload.encode("utf-8"), hashlib.sha256
    ).hexdigest()  # lowercase hex
    print(f"   signed payload : {payload}")
    print(f"   X-TIMESTAMP    : {timestamp}")
    print(f"   X-SIGNATURE    : {signature}")
    return {"X-API-KEY": API_KEY, "X-TIMESTAMP": timestamp, "X-SIGNATURE": signature}


def show_response(resp: requests.Response) -> None:
    print(f"   -> HTTP {resp.status_code} {resp.reason}")
    for name in ("Server", "Date", "Content-Type", "Content-Length", "WWW-Authenticate"):
        if name in resp.headers:
            print(f"      {name}: {resp.headers[name]}")
    if "Date" in resp.headers:
        skew = time.time() - parsedate_to_datetime(resp.headers["Date"]).timestamp()
        print(f"      clock difference to server: {skew:+.0f} s (allowed: 120 s)")
    body = resp.text if resp.headers.get("Content-Type", "").startswith(("application/json", "text")) else ""
    print(f"      body: {body[:500]!r}" if body else f"      body: <{len(resp.content)} bytes>")


def fail(step: str, resp: requests.Response) -> None:
    print(f"\nFAILED at step {step}: HTTP {resp.status_code}.")
    if resp.status_code == 401:
        print("The server rejected the API key / signature (401, empty body), so no OCR was done.")
    sys.exit(1)


def upload(pdf: Path) -> tuple[str, str]:
    uri = "/api/ocr/upload"
    print(f"\n1. Upload  POST {BASE_URL}{uri}   file={pdf.name} ({pdf.stat().st_size} bytes)")
    with pdf.open("rb") as fh:
        resp = requests.post(
            BASE_URL + uri,
            headers=signed_headers("POST", uri),
            files={"file": (pdf.name, fh, "application/pdf")},
            timeout=120,
        )
    show_response(resp)
    if resp.status_code != 200:
        fail("1 (upload)", resp)
    data = resp.json()
    return str(data["projectId"]), data["traceId"]


def wait_for_status(project_id: str, trace_id: str) -> str:
    uri = f"/api/sse/status/{trace_id}"
    print(f"\n2. Status  GET {BASE_URL}{uri}?projectId={project_id}   (Server-Sent Events)")
    resp = requests.get(
        BASE_URL + uri,
        headers=signed_headers("GET", uri),
        params={"projectId": project_id},
        stream=True,
        timeout=(10, 600),
    )
    show_response(resp)
    if resp.status_code != 200:
        fail("2 (status)", resp)
    last = ""
    for line in resp.iter_lines(decode_unicode=True):
        if line and line.startswith("data:"):
            last = line[5:].strip()
            print(f"      event: {last}")
            if last in ("OCR_SUCCESS", "QUEUED"):
                break
    resp.close()
    return last


def poll_progress(project_id: str, trace_id: str) -> None:
    uri = f"/api/ocr/progress/{trace_id}"
    for _ in range(120):
        print(f"\n3. Progress  GET {BASE_URL}{uri}?projectId={project_id}")
        resp = requests.get(
            BASE_URL + uri,
            headers=signed_headers("GET", uri),
            params={"projectId": project_id},
            timeout=30,
        )
        show_response(resp)
        if resp.status_code != 200:
            fail("3 (progress)", resp)
        if resp.json().get("status") == "OCR_SUCCESS":
            return
        time.sleep(10)
    print("\nGave up waiting for OCR_SUCCESS.")
    sys.exit(1)


def download(project_id: str, trace_id: str) -> bytes:
    uri = f"/api/ocr/download/{trace_id}"
    params = {
        "projectId": project_id,
        "outputFileType": OUTPUT_FILE_TYPE,
        "layoutAlgorithm": LAYOUT_ALGORITHM,
    }
    print(f"\n4. Download  GET {BASE_URL}{uri}?{requests.compat.urlencode(params)}")
    resp = requests.get(
        BASE_URL + uri, headers=signed_headers("GET", uri), params=params, timeout=120
    )
    show_response(resp)
    if resp.status_code != 200:
        fail("4 (download)", resp)
    return resp.content


def main() -> None:
    pdf = Path(sys.argv[1]) if len(sys.argv) > 1 else PDF_PATH
    print(f"OCR API V3.0 test   base URL: {BASE_URL}")
    print(f"X-API-KEY: {API_KEY[:3]}... ({len(API_KEY)} chars)")

    project_id, trace_id = upload(pdf)
    print(f"   projectId={project_id} traceId={trace_id}")

    if wait_for_status(project_id, trace_id) != "OCR_SUCCESS":
        poll_progress(project_id, trace_id)

    result = download(project_id, trace_id)
    out = pdf.with_suffix(f".ocr.{OUTPUT_FILE_TYPE}")
    out.write_bytes(result)
    print(f"\nSUCCESS. OCR output saved to {out}")
    if OUTPUT_FILE_TYPE == "txt":
        print("-" * 60)
        print(result.decode("utf-8", errors="replace"))
        print("-" * 60)


if __name__ == "__main__":
    main()
