import { describe, expect, it } from "vitest";

import { errorMessage, formatBytes, knownCodes } from "./messages";

describe("error messages", () => {
  it("reports page counts in both languages", () => {
    const d = { pages: 25, maxPages: 20 };
    expect(errorMessage("PAGE_LIMIT_EXCEEDED", "en", d)).toBe("The document has 25 pages; the maximum is 20.");
    expect(errorMessage("PAGE_LIMIT_EXCEEDED", "bn", d)).toBe("নথিতে 25 পৃষ্ঠা আছে, কিন্তু সর্বোচ্চ 20 পৃষ্ঠা গ্রহণযোগ্য।");
  });

  it("has both languages for every code and a safe fallback", () => {
    for (const code of knownCodes()) {
      expect(errorMessage(code, "bn", {}).length, code).toBeGreaterThan(5);
      expect(errorMessage(code, "en", {}).length, code).toBeGreaterThan(5);
    }
    expect(errorMessage("SOMETHING_NEW", "en")).toBe("Something went wrong. Please try again.");
    expect(errorMessage("HTTP_500", "bn")).toContain("ভুল");
  });

  it("covers every code the backend can return to a user", () => {
    const backendCodes = [
      "BAD_REQUEST", "UNAUTHORIZED", "INVALID_CREDENTIALS", "FORBIDDEN", "CSRF_FAILED", "NOT_FOUND", "JOB_NOT_FOUND",
      "CONFLICT", "JOB_NOT_COMPLETED", "LAST_ADMIN", "RESULT_UNAVAILABLE", "PAYLOAD_TOO_LARGE", "UNSUPPORTED_MEDIA_TYPE",
      "UNSUPPORTED_FORMAT", "VALIDATION_FAILED", "PAGE_LIMIT_EXCEEDED", "IMAGE_TOO_LARGE", "DOCUMENT_UNREADABLE",
      "DOCUMENT_ENCRYPTED", "WEAK_PASSWORD", "RATE_LIMITED", "TOO_MANY_ACTIVE_JOBS", "INTERNAL_ERROR",
      "GATEWAY_UNAVAILABLE", "GATEWAY_AUTH_FAILED", "GATEWAY_BAD_RESPONSE", "GATEWAY_UPLOAD_UNCERTAIN",
      "GATEWAY_TIMEOUT", "GATEWAY_OCR_FAILED", "BUSY",
    ];
    const known = new Set(knownCodes());
    expect(backendCodes.filter((c) => !known.has(c))).toEqual([]);
  });

  it("formats sizes", () => {
    expect(formatBytes(26_214_400)).toBe("25 MiB");
    expect(formatBytes(1536)).toBe("2 KiB");
    expect(formatBytes(12)).toBe("12 B");
    expect(errorMessage("PAYLOAD_TOO_LARGE", "en", { maxUploadBytes: 26_214_400 })).toContain("25 MiB");
  });
});
