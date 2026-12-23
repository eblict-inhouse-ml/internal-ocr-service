import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { api, ApiError, fetchText, resetCsrfToken, setUnauthorizedHandler } from "./api";

type Call = { url: string; init: RequestInit };

function mockFetch(handler: (url: string, init: RequestInit) => Response | Promise<Response>) {
  const calls: Call[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init: RequestInit) => {
      calls.push({ url, init });
      return handler(url, init);
    }),
  );
  return calls;
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
const header = (c: Call, name: string) => (c.init.headers as Record<string, string>)[name];

beforeEach(() => {
  resetCsrfToken();
  setUnauthorizedHandler(null);
});
afterEach(() => vi.unstubAllGlobals());

describe("CSRF header", () => {
  it("is fetched from /api/web/session once and sent on unsafe methods only", async () => {
    const calls = mockFetch((url) => (url === "/api/web/session" ? json({ csrfToken: "tok-1" }) : json({ ok: true })));

    await api.get("/api/web/jobs");
    expect(calls.map((c) => c.url)).toEqual(["/api/web/jobs"]);
    expect(header(calls[0]!, "X-CSRF-Token")).toBeUndefined();

    await api.post("/api/web/jobs", { a: 1 });
    await api.patch("/api/web/admin/users/1", { role: "user" });
    const unsafe = calls.filter((c) => c.init.method !== "GET");
    expect(unsafe.map((c) => header(c, "X-CSRF-Token"))).toEqual(["tok-1", "tok-1"]);
    expect(calls.filter((c) => c.url === "/api/web/session")).toHaveLength(1);
  });

  it("is attached to multipart uploads without a JSON content type", async () => {
    const calls = mockFetch((url) => (url === "/api/web/session" ? json({ csrfToken: "tok" }) : json({ id: "j" }, 202)));
    const form = new FormData();
    form.append("file", new Blob(["x"]), "a.png");
    await api.upload("/api/web/jobs", form);
    const upload = calls.find((c) => c.url === "/api/web/jobs")!;
    expect(header(upload, "X-CSRF-Token")).toBe("tok");
    expect(header(upload, "Content-Type")).toBeUndefined();
    expect(upload.init.body).toBe(form);
    expect(upload.init.credentials).toBe("same-origin");
  });

  it("is skipped for login, which has no session to fetch a token from", async () => {
    const calls = mockFetch(() => json({ username: "alice" }));
    await api.post("/api/web/auth/login", { u: 1 }, { skipCsrf: true, keepOnUnauthorized: true });
    expect(calls.map((c) => c.url)).toEqual(["/api/web/auth/login"]);
    expect(header(calls[0]!, "X-CSRF-Token")).toBeUndefined();
  });

  it("is refreshed once when the backend says CSRF_FAILED", async () => {
    let session = 0;
    let posts = 0;
    mockFetch((url) => {
      if (url === "/api/web/session") return json({ csrfToken: `tok-${++session}` });
      return ++posts === 1 ? json({ code: "CSRF_FAILED" }, 403) : json({ ok: true });
    });
    await expect(api.post("/api/web/jobs", {})).resolves.toEqual({ ok: true });
    expect(session).toBe(2);
    expect(posts).toBe(2);
  });
});

describe("errors", () => {
  it("carries code, status, details and request id", async () => {
    mockFetch(() => json({ code: "PAGE_LIMIT_EXCEEDED", requestId: "r-1", details: { pages: 25, maxPages: 20 } }, 422));
    const err = (await api.get("/api/web/jobs").catch((e: unknown) => e)) as ApiError;
    expect(err).toBeInstanceOf(ApiError);
    expect(err).toMatchObject({ status: 422, code: "PAGE_LIMIT_EXCEEDED", requestId: "r-1" });
    expect(err.text("en")).toBe("The document has 25 pages; the maximum is 20.");
    expect(err.text("bn")).toContain("25");
    expect(err.text("bn")).toContain("20");
  });

  it("maps a non-JSON failure to its status and a dropped connection to NETWORK_ERROR", async () => {
    mockFetch(() => new Response("<html>bad gateway</html>", { status: 502 }));
    await expect(api.get("/x")).rejects.toMatchObject({ code: "HTTP_502", status: 502 });
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("failed to fetch")));
    await expect(api.get("/x")).rejects.toMatchObject({ code: "NETWORK_ERROR", status: 0 });
  });

  it("redirects on 401 except when asked to keep it (login)", async () => {
    const handler = vi.fn();
    setUnauthorizedHandler(handler);
    mockFetch(() => json({ code: "UNAUTHORIZED" }, 401));
    await expect(api.get("/api/web/jobs")).rejects.toMatchObject({ status: 401 });
    expect(handler).toHaveBeenCalledTimes(1);

    mockFetch(() => json({ code: "INVALID_CREDENTIALS" }, 401));
    await expect(api.post("/api/web/auth/login", {}, { keepOnUnauthorized: true })).rejects.toMatchObject({
      code: "INVALID_CREDENTIALS",
    });
    expect(handler).toHaveBeenCalledTimes(1);
  });

  it("returns undefined for 204 and text for results", async () => {
    mockFetch((url) => (url === "/api/web/session" ? json({ csrfToken: "t" }) : new Response(null, { status: 204 })));
    await expect(api.post("/api/web/auth/logout")).resolves.toBeUndefined();
    mockFetch(() => new Response("নমুনা পাঠ্য", { status: 200 }));
    await expect(fetchText("/api/web/jobs/1/result?format=txt")).resolves.toBe("নমুনা পাঠ্য");
  });
});
