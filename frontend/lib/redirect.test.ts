import { describe, expect, it } from "vitest";

import { safeReturnTo } from "./redirect";

describe("safeReturnTo", () => {
  it("keeps same-site paths", () => {
    for (const ok of ["/", "/jobs", "/jobs/abc?x=1&y=2", "/admin/audit#top", "/a/b/c"]) {
      expect(safeReturnTo(ok)).toBe(ok);
    }
  });

  it("rejects absolute and protocol-relative URLs", () => {
    for (const bad of [
      "https://evil.example",
      "http://evil.example/x",
      "//evil.example",
      "///evil.example",
      "/\\evil.example",
      "\\\\evil.example",
      // eslint-disable-next-line no-script-url
      "javascript:alert(1)",
      "evil.example",
      "jobs",
      "",
      "/jobs\nSet-Cookie: x=1",
      "/jobs\\..\\x",
      "/\t/evil.example",
    ]) {
      expect(safeReturnTo(bad), JSON.stringify(bad)).toBe("/");
    }
  });

  it("falls back for missing values and honors a custom fallback", () => {
    expect(safeReturnTo(null)).toBe("/");
    expect(safeReturnTo(undefined)).toBe("/");
    expect(safeReturnTo("https://evil.example", "/jobs")).toBe("/jobs");
    expect(safeReturnTo("/" + "a".repeat(3000))).toBe("/");
  });
});
