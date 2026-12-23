import { stripBase, withBase } from "./base";
import { errorMessage, type Lang } from "./messages";

/** An error answered by the backend (`{code, message, requestId, details?}`) or a network failure. */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    readonly details?: Record<string, unknown>,
    readonly requestId?: string,
  ) {
    super(code);
    this.name = "ApiError";
  }

  /** User-facing text for this error. */
  text(lang: Lang = "bn"): string {
    return errorMessage(this.code, lang, this.details);
  }
}

let csrfToken: string | null = null;
let onUnauthorized: () => void = redirectToLogin;

/** Where a 401 sends the browser; tests replace it. */
export function setUnauthorizedHandler(handler: (() => void) | null): void {
  onUnauthorized = handler ?? redirectToLogin;
}

export function resetCsrfToken(): void {
  csrfToken = null;
}

function redirectToLogin(): void {
  if (typeof window === "undefined" || stripBase(window.location.pathname) === "/login") return;
  const here = stripBase(window.location.pathname) + window.location.search;
  // A full navigation on purpose: it drops all in-memory state of the old session.
  window.location.href = new URL(withBase(`/login?next=${encodeURIComponent(here)}`), window.location.origin).toString();
}

const UNSAFE = new Set(["POST", "PUT", "PATCH", "DELETE"]);

interface Options {
  json?: unknown;
  form?: FormData;
  signal?: AbortSignal;
  /** A 401 is an answer, not a signed-out session (the login form). */
  keepOnUnauthorized?: boolean;
  /** Send no CSRF token: only for login, which has no session to hold one yet. */
  skipCsrf?: boolean;
}

async function toError(res: Response): Promise<ApiError> {
  let body: { code?: string; details?: Record<string, unknown>; requestId?: string } = {};
  try {
    body = await res.json();
  } catch {
    // Not JSON (e.g. a proxy error page): fall back to the status.
  }
  return new ApiError(res.status, body.code ?? `HTTP_${res.status}`, body.details, body.requestId);
}

async function fetchCsrfToken(): Promise<string> {
  const res = await rawFetch("GET", "/api/web/session", {});
  if (!res.ok) throw await toError(res);
  const info = (await res.json()) as { csrfToken: string };
  csrfToken = info.csrfToken;
  return info.csrfToken;
}

async function rawFetch(method: string, path: string, opts: Options, csrf?: string): Promise<Response> {
  const headers: Record<string, string> = {};
  if (opts.json !== undefined) headers["Content-Type"] = "application/json";
  if (csrf) headers["X-CSRF-Token"] = csrf;
  try {
    return await fetch(withBase(path), {
      method,
      headers,
      body: opts.form ?? (opts.json !== undefined ? JSON.stringify(opts.json) : undefined),
      credentials: "same-origin",
      signal: opts.signal,
    });
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") throw err;
    throw new ApiError(0, "NETWORK_ERROR");
  }
}

/**
 * Same-origin request to the backend. State-changing methods carry the CSRF
 * token (fetched from `/api/web/session` once and cached; refreshed once if the
 * backend rejects it). A 401 sends the browser to the login page.
 */
export async function request<T>(method: string, path: string, opts: Options = {}): Promise<T> {
  const unsafe = UNSAFE.has(method) && !opts.skipCsrf;
  let token = unsafe ? (csrfToken ?? (await fetchCsrfToken())) : undefined;
  let res = await rawFetch(method, path, opts, token);

  if (unsafe && res.status === 403) {
    const err = await toError(res.clone());
    if (err.code === "CSRF_FAILED") {
      csrfToken = null;
      token = await fetchCsrfToken();
      res = await rawFetch(method, path, opts, token);
    }
  }

  if (!res.ok) {
    const err = await toError(res);
    if (err.status === 401 && !opts.keepOnUnauthorized) {
      csrfToken = null;
      onUnauthorized();
    }
    throw err;
  }
  if (res.status === 204) return undefined as T;
  return (await res.json()) as T;
}

export const api = {
  get: <T>(path: string, opts?: Options) => request<T>("GET", path, opts),
  post: <T>(path: string, json?: unknown, opts?: Options) => request<T>("POST", path, { ...opts, json }),
  patch: <T>(path: string, json?: unknown, opts?: Options) => request<T>("PATCH", path, { ...opts, json }),
  upload: <T>(path: string, form: FormData, opts?: Options) => request<T>("POST", path, { ...opts, form }),
};

/** Text of a result (for the preview): plain `fetch`, no JSON parsing. */
export async function fetchText(path: string, signal?: AbortSignal): Promise<string> {
  const res = await rawFetch("GET", path, { signal });
  if (!res.ok) {
    const err = await toError(res);
    if (err.status === 401) onUnauthorized();
    throw err;
  }
  return res.text();
}
