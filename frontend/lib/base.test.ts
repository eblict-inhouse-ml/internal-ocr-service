import { afterEach, describe, expect, it, vi } from "vitest";

import { api, resetCsrfToken, setUnauthorizedHandler } from "./api";
import { basePath, stripBase, withBase } from "./base";

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

describe("base path", () => {
  it("is empty by default and prefixes when set", () => {
    expect(basePath()).toBe("");
    expect(withBase("/api/x")).toBe("/api/x");
    vi.stubEnv("NEXT_PUBLIC_BASE_PATH", "/intOCR");
    expect(withBase("/api/x")).toBe("/intOCR/api/x");
    expect(stripBase("/intOCR/jobs/1")).toBe("/jobs/1");
    expect(stripBase("/intOCR")).toBe("/");
    expect(stripBase("/intOCRx/jobs")).toBe("/intOCRx/jobs");
    expect(stripBase("/other")).toBe("/other");
  });

  it("prefixes every API call, including the CSRF token fetch", async () => {
    vi.stubEnv("NEXT_PUBLIC_BASE_PATH", "/intOCR");
    resetCsrfToken();
    setUnauthorizedHandler(() => {});
    const urls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        urls.push(url);
        return new Response(JSON.stringify(url.endsWith("/session") ? { csrfToken: "t" } : {}), { status: 200 });
      }),
    );
    await api.get("/api/web/jobs");
    await api.post("/api/web/jobs", {});
    expect(urls).toEqual(["/intOCR/api/web/jobs", "/intOCR/api/web/session", "/intOCR/api/web/jobs"]);
  });
});
