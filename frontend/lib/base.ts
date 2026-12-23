/**
 * The URL path prefix the app is served under (e.g. `/intOCR` behind the shared
 * gateway), or "". Fixed at build time (`NEXT_PUBLIC_BASE_PATH`, which is also Next's
 * `basePath`); the backend and the proxy must be configured with the same value.
 */
export function basePath(): string {
  return process.env.NEXT_PUBLIC_BASE_PATH ?? "";
}

/** A root-relative URL for the browser (`fetch`, `EventSource`, plain links, hard navigations). */
export function withBase(path: string): string {
  return basePath() + path;
}

/** `pathname` without the base path (what Next's router and `?next=` use). */
export function stripBase(pathname: string): string {
  const base = basePath();
  return base && (pathname === base || pathname.startsWith(`${base}/`)) ? pathname.slice(base.length) || "/" : pathname;
}
