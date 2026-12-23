"use client";

import { useRouter, useSearchParams } from "next/navigation";
import { useState } from "react";

import { api, resetCsrfToken } from "@/lib/api";
import { useLang, useT } from "@/lib/i18n";
import { safeReturnTo } from "@/lib/redirect";

import { ErrorNote } from "./ErrorNote";

export function LoginForm() {
  const t = useT();
  const { lang, setLang } = useLang();
  const router = useRouter();
  const params = useSearchParams();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      // No session yet, so no CSRF token: the backend checks the Origin header for login.
      await api.post("/api/web/auth/login", { username, password }, { keepOnUnauthorized: true, skipCsrf: true });
      resetCsrfToken();
      // Only a same-site path is honored; anything else goes home.
      router.replace(safeReturnTo(params.get("next")));
    } catch (err) {
      setError(err);
      setPassword("");
    } finally {
      setBusy(false);
    }
  }

  return (
    <main className="mx-auto mt-24 max-w-sm px-4">
      <form onSubmit={submit} className="space-y-4 rounded-lg border border-slate-200 bg-white p-6 shadow-sm">
        <div className="flex items-center justify-between">
          <h1 className="text-xl font-semibold">{t("login.title")}</h1>
          <button type="button" onClick={() => setLang(lang === "bn" ? "en" : "bn")} className="text-sm text-slate-600">
            {t("lang.toggle")}
          </button>
        </div>
        <ErrorNote error={error} />
        <label className="block text-sm">
          <span className="mb-1 block text-slate-700">{t("login.username")}</span>
          <input
            value={username}
            onChange={(e) => setUsername(e.target.value)}
            autoComplete="username"
            required
            className="w-full rounded border border-slate-300 px-3 py-2"
          />
        </label>
        <label className="block text-sm">
          <span className="mb-1 block text-slate-700">{t("login.password")}</span>
          <input
            type="password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            autoComplete="current-password"
            required
            className="w-full rounded border border-slate-300 px-3 py-2"
          />
        </label>
        <button
          type="submit"
          disabled={busy}
          className="w-full rounded bg-slate-900 px-3 py-2 font-medium text-white disabled:opacity-60"
        >
          {busy ? t("login.busy") : t("login.submit")}
        </button>
      </form>
    </main>
  );
}
