"use client";

import { useEffect, useState } from "react";

import { api } from "@/lib/api";
import { formatTime, useLang, useT } from "@/lib/i18n";
import type { AuditEntry, AuditPage } from "@/lib/types";

import { ErrorNote } from "./ErrorNote";

export const AUDIT_ACTIONS = [
  "auth.login", "auth.logout", "auth.password_change", "admin.bootstrap", "admin.rekey",
  "user.create", "user.password_reset", "user.role_change", "user.disable", "user.enable",
  "client.create", "client.update", "client.rotate", "client.revoke",
  "job.submit", "job.download",
];

interface Filters {
  action: string;
  actor: string;
  from: string;
  to: string;
}
const EMPTY: Filters = { action: "", actor: "", from: "", to: "" };

function query(f: Filters, cursor: number | null): string {
  const p = new URLSearchParams({ limit: "50" });
  if (f.action) p.set("action", f.action);
  if (f.actor.trim()) p.set("actor", f.actor.trim());
  if (f.from) p.set("from", new Date(f.from).toISOString());
  if (f.to) p.set("to", new Date(f.to).toISOString());
  if (cursor !== null) p.set("cursor", String(cursor));
  return `/api/web/admin/audit?${p.toString()}`;
}

export function AuditAdmin() {
  const t = useT();
  const { lang } = useLang();
  const [draft, setDraft] = useState<Filters>(EMPTY);
  const [applied, setApplied] = useState<Filters>(EMPTY);
  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [next, setNext] = useState<number | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<unknown>(null);

  // Reload from the first page whenever the applied filters change.
  useEffect(() => {
    let cancelled = false;
    api
      .get<AuditPage>(query(applied, null))
      .then((page) => {
        if (cancelled) return;
        setEntries(page.entries);
        setNext(page.nextCursor);
        setLoaded(true);
        setError(null);
      })
      .catch((err) => !cancelled && setError(err));
    return () => {
      cancelled = true;
    };
  }, [applied]);

  async function more() {
    if (next === null) return;
    try {
      const page = await api.get<AuditPage>(query(applied, next));
      setEntries((prev) => [...prev, ...page.entries]);
      setNext(page.nextCursor);
    } catch (err) {
      setError(err);
    }
  }

  const field = "w-full rounded border border-slate-300 px-2 py-1.5";
  return (
    <section className="space-y-4">
      <h1 className="text-xl font-semibold">{t("audit.title")}</h1>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          setApplied(draft);
        }}
        className="grid gap-3 rounded border border-slate-200 bg-white p-4 text-sm sm:grid-cols-5"
      >
        <label>
          <span className="mb-1 block">{t("audit.action")}</span>
          <select value={draft.action} onChange={(e) => setDraft({ ...draft, action: e.target.value })} className={field}>
            <option value="">{t("audit.anyAction")}</option>
            {AUDIT_ACTIONS.map((a) => (
              <option key={a} value={a}>
                {a}
              </option>
            ))}
          </select>
        </label>
        <label>
          <span className="mb-1 block">{t("audit.actor")}</span>
          <input value={draft.actor} onChange={(e) => setDraft({ ...draft, actor: e.target.value })} className={field} />
        </label>
        <label>
          <span className="mb-1 block">{t("audit.from")}</span>
          <input type="datetime-local" value={draft.from} onChange={(e) => setDraft({ ...draft, from: e.target.value })} className={field} />
        </label>
        <label>
          <span className="mb-1 block">{t("audit.to")}</span>
          <input type="datetime-local" value={draft.to} onChange={(e) => setDraft({ ...draft, to: e.target.value })} className={field} />
        </label>
        <div className="flex items-end">
          <button type="submit" className="rounded bg-slate-900 px-3 py-2 font-medium text-white">
            {t("audit.filter")}
          </button>
        </div>
      </form>
      <ErrorNote error={error} />
      {loaded && entries.length === 0 ? <p className="text-slate-500">{t("audit.empty")}</p> : null}
      {entries.length > 0 ? (
        <div className="overflow-x-auto rounded border border-slate-200 bg-white">
          <table className="w-full text-left text-sm">
            <thead className="bg-slate-50 text-slate-600">
              <tr>
                <th className="px-3 py-2">{t("audit.time")}</th>
                <th className="px-3 py-2">{t("audit.action")}</th>
                <th className="px-3 py-2">{t("audit.actor")}</th>
                <th className="px-3 py-2">{t("audit.target")}</th>
                <th className="px-3 py-2">{t("audit.outcome")}</th>
                <th className="px-3 py-2">{t("audit.ip")}</th>
              </tr>
            </thead>
            <tbody>
              {entries.map((e) => (
                <tr key={e.id} className="border-t border-slate-100">
                  <td className="px-3 py-2 whitespace-nowrap">{formatTime(e.at, lang)}</td>
                  <td className="px-3 py-2">{e.action}</td>
                  <td className="px-3 py-2 break-all">{e.actorId ?? e.actorKind}</td>
                  <td className="px-3 py-2 break-all">{e.targetId ? `${e.targetKind ?? ""} ${e.targetId}`.trim() : "—"}</td>
                  <td className={`px-3 py-2 ${e.outcome === "failure" ? "text-red-700" : ""}`}>{e.outcome}</td>
                  <td className="px-3 py-2">{e.sourceIp ?? "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}
      {next !== null ? (
        <button type="button" onClick={() => void more()} className="rounded border border-slate-300 bg-white px-3 py-1.5 text-sm hover:bg-slate-100">
          {t("jobs.more")}
        </button>
      ) : null}
    </section>
  );
}
