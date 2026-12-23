/**
 * A post-login destination, accepted only when it is a path on this site:
 * one leading `/`, not `//` or `/\` (which browsers read as another host),
 * and no control characters. Anything else gives `fallback`.
 */
export function safeReturnTo(raw: string | null | undefined, fallback = "/"): string {
  if (typeof raw !== "string" || raw.length === 0 || raw.length > 2048) return fallback;
  if (!raw.startsWith("/") || raw.startsWith("//") || raw.startsWith("/\\")) return fallback;
  if (/[\u0000-\u001f\u007f]/.test(raw) || raw.includes("\\")) return fallback;
  try {
    const resolved = new URL(raw, "http://same.site");
    if (resolved.origin !== "http://same.site") return fallback;
  } catch {
    return fallback;
  }
  return raw;
}
