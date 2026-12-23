"use client";

import Link from "next/link";
import { useCallback, useEffect, useState } from "react";

import { api } from "@/lib/api";
import { formatTime, useLang, useT } from "@/lib/i18n";
import type { Job, JobPage } from "@/lib/types";

import { ErrorNote } from "./ErrorNote";
import { StatusBadge } from "./StatusBadge";

const PAGE_SIZE = 20;

export function JobList() {
  const t = useT();
  const { lang } = useLang();
  const [jobs, setJobs] = useState<Job[]>([]);
  const [next, setNext] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);

  const fetchPage = useCallback((cursor: string | null) => {
    const query = `limit=${PAGE_SIZE}${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ""}`;
    return api.get<JobPage>(`/api/web/jobs?${query}`);
  }, []);

  // First page. State is set from the promise, not synchronously in the effect.
  useEffect(() => {
    let cancelled = false;
    fetchPage(null)
      .then((page) => {
        if (cancelled) return;
        setJobs(page.jobs);
        setNext(page.nextCursor);
        setLoaded(true);
      })
      .catch((err) => !cancelled && setError(err));
    return () => {
      cancelled = true;
    };
  }, [fetchPage]);

  async function loadMore() {
    if (!next) return;
    setBusy(true);
    setError(null);
    try {
      const page = await fetchPage(next);
      setJobs((prev) => [...prev, ...page.jobs]);
      setNext(page.nextCursor);
    } catch (err) {
      setError(err);
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="space-y-4">
      <h1 className="text-xl font-semibold">{t("jobs.title")}</h1>
      <ErrorNote error={error} />
      {loaded && jobs.length === 0 ? <p className="text-slate-500">{t("jobs.empty")}</p> : null}
      {jobs.length > 0 ? (
        <div className="overflow-x-auto rounded border border-slate-200 bg-white">
          <table className="w-full text-left text-sm">
            <thead className="bg-slate-50 text-slate-600">
              <tr>
                <th className="px-3 py-2">{t("jobs.file")}</th>
                <th className="px-3 py-2">{t("jobs.pages")}</th>
                <th className="px-3 py-2">{t("jobs.status")}</th>
                <th className="px-3 py-2">{t("jobs.created")}</th>
              </tr>
            </thead>
            <tbody>
              {jobs.map((j) => (
                <tr key={j.id} className="border-t border-slate-100">
                  <td className="px-3 py-2">
                    <Link href={`/jobs/${j.id}`} className="text-blue-700 hover:underline break-all">
                      {j.filename}
                    </Link>
                  </td>
                  <td className="px-3 py-2">{j.pages}</td>
                  <td className="px-3 py-2">
                    <StatusBadge status={j.status} />
                  </td>
                  <td className="px-3 py-2 whitespace-nowrap">{formatTime(j.createdAt, lang)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}
      {next ? (
        <button type="button" onClick={() => void loadMore()} disabled={busy} className="rounded border border-slate-300 bg-white px-3 py-1.5 text-sm hover:bg-slate-100 disabled:opacity-50">
          {t("jobs.more")}
        </button>
      ) : null}
    </section>
  );
}
