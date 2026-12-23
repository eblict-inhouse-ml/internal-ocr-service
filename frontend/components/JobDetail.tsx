"use client";

import Link from "next/link";
import { useEffect, useState } from "react";

import { fetchText } from "@/lib/api";
import { withBase } from "@/lib/base";
import { formatTime, useLang, useT } from "@/lib/i18n";
import { errorMessage, formatBytes } from "@/lib/messages";
import { useJobStream, type StreamOptions } from "@/lib/useJobStream";

import { ErrorNote } from "./ErrorNote";
import { StatusBadge } from "./StatusBadge";

export function JobDetail({ id, stream }: { id: string; stream?: StreamOptions }) {
  const t = useT();
  const { lang } = useLang();
  const { job, error, mode } = useJobStream(id, stream);
  const [text, setText] = useState<string | null>(null);
  const [previewError, setPreviewError] = useState<unknown>(null);
  const completed = job?.status === "completed";

  useEffect(() => {
    if (!completed) return;
    let cancelled = false;
    fetchText(`/api/web/jobs/${encodeURIComponent(id)}/result?format=txt`)
      .then((value) => !cancelled && setText(value))
      .catch((e) => !cancelled && setPreviewError(e));
    return () => {
      cancelled = true;
    };
  }, [completed, id]);

  const p = job?.progress;
  const known = p && p.processedPages != null && p.totalPages != null;
  const resultUrl = (format: string) => withBase(`/api/web/jobs/${encodeURIComponent(id)}/result?format=${format}`);

  return (
    <section className="space-y-4">
      <Link href="/jobs" className="text-sm text-slate-600 hover:underline">
        ← {t("job.back")}
      </Link>
      <ErrorNote error={error} />
      {job ? (
        <>
          <header className="flex flex-wrap items-center gap-3">
            <h1 className="text-xl font-semibold break-all">{job.filename}</h1>
            <StatusBadge status={job.status} />
          </header>
          <p className="text-sm text-slate-600">
            {job.pages} · {formatBytes(job.sizeBytes)} · {formatTime(job.createdAt, lang)}
          </p>
          {known ? (
            <p data-testid="progress" className="font-medium">
              {t("job.progress", { done: p.processedPages ?? 0, total: p.totalPages ?? 0 })}
            </p>
          ) : null}
          {mode === "reconnecting" ? <p className="text-sm text-amber-700">{t("job.reconnecting")}</p> : null}
          {mode === "polling" ? <p className="text-sm text-amber-700">{t("job.polling")}</p> : null}
          {job.status === "failed" && job.error ? <ErrorNoteCode code={job.error.code} /> : null}
          {completed ? (
            <div className="space-y-3">
              <div className="flex gap-3">
                <a href={resultUrl("txt")} download className="rounded border border-slate-300 bg-white px-3 py-1.5 text-sm hover:bg-slate-100">
                  {t("job.downloadTxt")}
                </a>
                <a href={resultUrl("docx")} download className="rounded border border-slate-300 bg-white px-3 py-1.5 text-sm hover:bg-slate-100">
                  {t("job.downloadDocx")}
                </a>
              </div>
              <h2 className="font-semibold">{t("job.preview")}</h2>
              <ErrorNote error={previewError} />
              {/* OCR output is untrusted: a text node inside <pre>, never HTML. */}
              {text !== null ? (
                <pre data-testid="preview" className="max-h-[32rem] overflow-auto rounded border border-slate-200 bg-white p-4 text-sm whitespace-pre-wrap">
                  {text}
                </pre>
              ) : null}
            </div>
          ) : null}
        </>
      ) : error ? null : (
        <p className="text-slate-500">{t("common.loading")}</p>
      )}
    </section>
  );
}

function ErrorNoteCode({ code }: { code: string }) {
  const { lang } = useLang();
  return (
    <p role="alert" className="rounded border border-red-300 bg-red-50 px-3 py-2 text-sm text-red-800">
      {errorMessage(code, lang)}
    </p>
  );
}
