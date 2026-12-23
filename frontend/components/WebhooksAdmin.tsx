"use client";

import { formatTime, useLang, useT } from "@/lib/i18n";
import type { WebhookSnapshot } from "@/lib/types";
import { useApiData } from "@/lib/useApiData";

import { ErrorNote } from "./ErrorNote";

export function WebhooksAdmin() {
  const t = useT();
  const { lang } = useLang();
  const { data, error } = useApiData<WebhookSnapshot>("/api/web/admin/webhook-deliveries");
  const snap = data?.snapshot;

  return (
    <section className="space-y-4">
      <h1 className="text-xl font-semibold">{t("webhooks.title")}</h1>
      <ErrorNote error={error} />
      {data && !data.enabled ? <p className="text-slate-600">{t("webhooks.disabled")}</p> : null}
      {data?.enabled ? (
        <>
          {snap ? <p className="text-sm text-slate-500">{t("webhooks.fetched", { time: formatTime(snap.fetchedAt, lang) })}</p> : null}
          {snap?.error ? <p role="alert" className="rounded border border-amber-300 bg-amber-50 px-3 py-2 text-sm">{t("webhooks.pollError")}</p> : null}
          {!snap || snap.deliveries.length === 0 ? (
            <p className="text-slate-500">{t("webhooks.empty")}</p>
          ) : (
            <div className="overflow-x-auto rounded border border-slate-200 bg-white">
              <table className="w-full text-left text-sm">
                <thead className="bg-slate-50 text-slate-600">
                  <tr>
                    <th className="px-3 py-2">{t("webhooks.event")}</th>
                    <th className="px-3 py-2">{t("webhooks.status")}</th>
                    <th className="px-3 py-2">{t("webhooks.attempts")}</th>
                    <th className="px-3 py-2">{t("webhooks.lastResponse")}</th>
                    <th className="px-3 py-2">{t("webhooks.lastError")}</th>
                  </tr>
                </thead>
                <tbody>
                  {snap.deliveries.map((d) => (
                    <tr key={d.eventId} className="border-t border-slate-100">
                      <td className="px-3 py-2 break-all">{d.eventId}</td>
                      <td className={`px-3 py-2 font-medium ${d.status === "EXHAUSTED" ? "text-red-700" : ""}`}>{d.status}</td>
                      <td className="px-3 py-2">{d.attemptCount ?? "—"}</td>
                      <td className="px-3 py-2">{d.lastResponseStatus ?? "—"}</td>
                      <td className="px-3 py-2 break-words">{d.lastError ?? "—"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      ) : null}
    </section>
  );
}
