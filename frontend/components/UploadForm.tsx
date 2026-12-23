"use client";

import { useRouter } from "next/navigation";
import { useEffect, useRef, useState } from "react";

import { api, ApiError } from "@/lib/api";
import { useT } from "@/lib/i18n";
import { formatBytes } from "@/lib/messages";
import type { PublicConfig } from "@/lib/types";

import { ErrorNote } from "./ErrorNote";

const EXTENSIONS = ["pdf", "png", "jpg", "jpeg", "tif", "tiff"];

function typeAccepted(file: File, cfg: PublicConfig): boolean {
  if (file.type && cfg.acceptedTypes.includes(file.type)) return true;
  // Some browsers report no type for TIFF; fall back to the extension.
  const ext = file.name.split(".").pop()?.toLowerCase() ?? "";
  return !file.type && EXTENSIONS.includes(ext);
}

export function UploadForm() {
  const t = useT();
  const router = useRouter();
  const input = useRef<HTMLInputElement>(null);
  const [cfg, setCfg] = useState<PublicConfig | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [busy, setBusy] = useState(false);
  const [dragging, setDragging] = useState(false);

  // The limits come from the backend at runtime, so a changed OCR_MAX_PAGES
  // shows up after a reload with no frontend rebuild.
  useEffect(() => {
    let cancelled = false;
    api
      .get<PublicConfig>("/api/web/config")
      .then((c) => !cancelled && setCfg(c))
      .catch((e) => !cancelled && setError(e));
    return () => {
      cancelled = true;
    };
  }, []);

  function choose(next: File | undefined) {
    setError(null);
    if (!next || !cfg) return;
    if (next.size > cfg.maxUploadBytes) {
      setFile(null);
      setError(new ApiError(0, "CLIENT_FILE_TOO_LARGE", { maxUploadBytes: cfg.maxUploadBytes }));
      return;
    }
    if (!typeAccepted(next, cfg)) {
      setFile(null);
      setError(new ApiError(0, "UNSUPPORTED_MEDIA_TYPE"));
      return;
    }
    setFile(next);
  }

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (!file) return;
    setBusy(true);
    setError(null);
    try {
      const form = new FormData();
      form.append("file", file, file.name);
      const job = await api.upload<{ id: string }>("/api/web/jobs", form);
      router.push(`/jobs/${job.id}`);
    } catch (err) {
      setError(err);
      setBusy(false);
    }
  }

  return (
    <section className="mx-auto max-w-2xl space-y-4">
      <h1 className="text-xl font-semibold">{t("upload.title")}</h1>
      {cfg ? (
        <ul className="text-sm text-slate-600" aria-label="limits">
          <li>{t("upload.maxPages", { n: cfg.maxPages })}</li>
          <li>{t("upload.maxSize", { size: formatBytes(cfg.maxUploadBytes) })}</li>
          <li>{t("upload.types", { types: cfg.acceptedTypes.map((m) => m.split("/")[1]?.toUpperCase()).join(", ") })}</li>
        </ul>
      ) : null}
      <ErrorNote error={error} />
      <form onSubmit={submit} className="space-y-4">
        <div
          onDragOver={(e) => {
            e.preventDefault();
            setDragging(true);
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={(e) => {
            e.preventDefault();
            setDragging(false);
            choose(e.dataTransfer.files[0]);
          }}
          className={`rounded-lg border-2 border-dashed p-8 text-center ${dragging ? "border-slate-900 bg-slate-100" : "border-slate-300 bg-white"}`}
        >
          <p className="text-slate-600">{t("upload.drop")}</p>
          <input
            ref={input}
            type="file"
            data-testid="file-input"
            accept={cfg?.acceptedTypes.join(",")}
            onChange={(e) => choose(e.target.files?.[0])}
            className="sr-only"
            aria-label={t("upload.choose")}
          />
          <button type="button" onClick={() => input.current?.click()} disabled={!cfg} className="mt-3 rounded border border-slate-300 px-3 py-1.5 text-sm hover:bg-slate-100">
            {t("upload.choose")}
          </button>
          {file ? <p className="mt-3 text-sm">{t("upload.selected", { name: file.name, size: formatBytes(file.size) })}</p> : null}
        </div>
        <button type="submit" disabled={!file || busy} className="rounded bg-slate-900 px-4 py-2 font-medium text-white disabled:opacity-50">
          {busy ? t("upload.busy") : t("upload.submit")}
        </button>
      </form>
    </section>
  );
}
