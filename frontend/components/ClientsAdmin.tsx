"use client";

import { useState } from "react";

import { api } from "@/lib/api";
import { formatTime, useLang, useT } from "@/lib/i18n";
import type { ClientRow, IssuedClient } from "@/lib/types";
import { useApiData } from "@/lib/useApiData";

import { ErrorNote } from "./ErrorNote";
import { SecretOnce } from "./SecretOnce";

const lines = (text: string) => text.split("\n").map((l) => l.trim()).filter(Boolean);

export function ClientsAdmin() {
  const t = useT();
  const { lang } = useLang();
  const { data: clients, error: loadError, reload } = useApiData<ClientRow[]>("/api/web/admin/clients");
  const [error, setError] = useState<unknown>(null);
  const [form, setForm] = useState({ name: "", allowlist: "", rate: "" });
  const [secret, setSecret] = useState<{ clientId: string; value: string } | null>(null);
  const [editing, setEditing] = useState<{ id: string; allowlist: string; rate: string } | null>(null);

  async function act(work: () => Promise<void>) {
    setError(null);
    try {
      await work();
      reload();
    } catch (err) {
      setError(err);
    }
  }

  const show = (issued: IssuedClient) => setSecret({ clientId: issued.clientId, value: issued.secret });

  return (
    <section className="space-y-6">
      <h1 className="text-xl font-semibold">{t("clients.title")}</h1>
      <ErrorNote error={error ?? loadError} />
      {secret ? <SecretOnce clientId={secret.clientId} secret={secret.value} onClose={() => setSecret(null)} /> : null}

      <form
        onSubmit={(e) => {
          e.preventDefault();
          void act(async () => {
            const body: Record<string, unknown> = { name: form.name, ipAllowlist: lines(form.allowlist) };
            if (form.rate) body.rateLimitPerMin = Number(form.rate);
            show(await api.post<IssuedClient>("/api/web/admin/clients", body));
            setForm({ name: "", allowlist: "", rate: "" });
          });
        }}
        className="grid gap-3 rounded border border-slate-200 bg-white p-4 sm:grid-cols-4"
      >
        <label className="text-sm">
          <span className="mb-1 block">{t("clients.name")}</span>
          <input value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} required className="w-full rounded border border-slate-300 px-2 py-1.5" />
        </label>
        <label className="text-sm sm:col-span-2">
          <span className="mb-1 block">{t("clients.allowlist")}</span>
          <textarea value={form.allowlist} onChange={(e) => setForm({ ...form, allowlist: e.target.value })} rows={2} className="w-full rounded border border-slate-300 px-2 py-1.5" />
        </label>
        <label className="text-sm">
          <span className="mb-1 block">{t("clients.rate")}</span>
          <input type="number" min={1} value={form.rate} onChange={(e) => setForm({ ...form, rate: e.target.value })} className="w-full rounded border border-slate-300 px-2 py-1.5" />
        </label>
        <div className="sm:col-span-4">
          <button type="submit" className="rounded bg-slate-900 px-3 py-2 text-sm font-medium text-white">
            {t("clients.create")}
          </button>
        </div>
      </form>

      <div className="space-y-3">
        {(clients ?? []).map((c) => (
          <article key={c.id} className="space-y-2 rounded border border-slate-200 bg-white p-4 text-sm">
            <header className="flex flex-wrap items-center gap-3">
              <h2 className="font-semibold">{c.name}</h2>
              <code className="rounded bg-slate-100 px-1.5 py-0.5">{c.clientId}</code>
              {!c.isActive ? <span className="rounded bg-red-100 px-2 py-0.5 text-xs text-red-800">{t("clients.revoked")}</span> : null}
            </header>
            <p className="text-slate-600">
              {t("clients.rate")}: {c.rateLimitPerMin} · {formatTime(c.createdAt, lang)}
            </p>
            <p className="text-slate-600 break-all">{c.ipAllowlist.length ? c.ipAllowlist.join(", ") : "—"}</p>
            {c.isActive ? (
              <div className="flex flex-wrap gap-2">
                <button type="button" className="rounded border border-slate-300 px-2 py-1" onClick={() => setEditing(editing?.id === c.id ? null : { id: c.id, allowlist: c.ipAllowlist.join("\n"), rate: String(c.rateLimitPerMin) })}>
                  {t("clients.edit")}
                </button>
                <button
                  type="button"
                  className="rounded border border-slate-300 px-2 py-1"
                  onClick={() => {
                    if (window.confirm(t("clients.confirmRotate"))) void act(async () => show(await api.post<IssuedClient>(`/api/web/admin/clients/${c.id}/rotate`)));
                  }}
                >
                  {t("clients.rotate")}
                </button>
                <button
                  type="button"
                  className="rounded border border-red-300 px-2 py-1 text-red-700"
                  onClick={() => {
                    if (window.confirm(t("clients.confirmRevoke"))) void act(async () => void (await api.post(`/api/web/admin/clients/${c.id}/revoke`)));
                  }}
                >
                  {t("clients.revoke")}
                </button>
              </div>
            ) : null}
            {editing?.id === c.id ? (
              <form
                className="grid gap-2 sm:grid-cols-3"
                onSubmit={(e) => {
                  e.preventDefault();
                  void act(async () => {
                    await api.patch(`/api/web/admin/clients/${c.id}`, { ipAllowlist: lines(editing.allowlist), rateLimitPerMin: Number(editing.rate) });
                    setEditing(null);
                  });
                }}
              >
                <label className="sm:col-span-2">
                  <span className="mb-1 block">{t("clients.allowlist")}</span>
                  <textarea value={editing.allowlist} onChange={(e) => setEditing({ ...editing, allowlist: e.target.value })} rows={2} className="w-full rounded border border-slate-300 px-2 py-1.5" />
                </label>
                <label>
                  <span className="mb-1 block">{t("clients.rate")}</span>
                  <input type="number" min={1} value={editing.rate} onChange={(e) => setEditing({ ...editing, rate: e.target.value })} className="w-full rounded border border-slate-300 px-2 py-1.5" />
                </label>
                <div>
                  <button type="submit" className="rounded bg-slate-900 px-3 py-1.5 text-white">
                    {t("common.save")}
                  </button>
                </div>
              </form>
            ) : null}
          </article>
        ))}
      </div>
    </section>
  );
}
