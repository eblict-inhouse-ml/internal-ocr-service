import { vi } from "vitest";

import { resetCsrfToken, setUnauthorizedHandler } from "@/lib/api";

export interface RecordedCall {
  method: string;
  url: string;
  headers: Record<string, string>;
  body: BodyInit | null | undefined;
}

type Reply = unknown | Response | ((call: RecordedCall) => unknown | Response);

/**
 * Replaces `fetch` with a router. Keys are `"METHOD /path?query"`; a key
 * without a query also matches any query. Replies are JSON bodies, `Response`
 * objects, or functions of the call.
 */
export function mockApi(routes: Record<string, Reply>) {
  resetCsrfToken();
  setUnauthorizedHandler(() => {});
  const calls: RecordedCall[] = [];
  const full: Record<string, Reply> = { "GET /api/web/session": { csrfToken: "test-csrf" }, ...routes };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init: RequestInit = {}) => {
      const call: RecordedCall = {
        method: init.method ?? "GET",
        url,
        headers: (init.headers ?? {}) as Record<string, string>,
        body: init.body,
      };
      calls.push(call);
      const key = `${call.method} ${url}`;
      const reply = full[key] ?? full[`${call.method} ${url.split("?")[0]}`];
      if (reply === undefined) return jsonResponse({ code: "NOT_FOUND" }, 404);
      const value = typeof reply === "function" ? (reply as (c: RecordedCall) => unknown)(call) : reply;
      return value instanceof Response ? value : jsonResponse(value);
    }),
  );
  return calls;
}

export function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
}

export function apiError(code: string, status: number, details?: Record<string, unknown>): Response {
  return jsonResponse({ code, message: code, requestId: "req-1", details }, status);
}

export function job(overrides: Record<string, unknown> = {}) {
  return {
    id: "job-1",
    status: "processing",
    filename: "scan.pdf",
    mediaType: "application/pdf",
    pages: 12,
    sizeBytes: 2048,
    progress: null,
    error: null,
    createdAt: "2026-11-04T10:00:00Z",
    updatedAt: "2026-11-04T10:00:00Z",
    finishedAt: null,
    ...overrides,
  };
}
