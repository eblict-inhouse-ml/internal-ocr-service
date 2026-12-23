"use client";

import { useT } from "@/lib/i18n";
import type { JobStatus } from "@/lib/types";

const COLORS: Record<JobStatus, string> = {
  submitting: "bg-slate-100 text-slate-700",
  processing: "bg-blue-100 text-blue-800",
  queued: "bg-amber-100 text-amber-800",
  completed: "bg-green-100 text-green-800",
  failed: "bg-red-100 text-red-800",
};

export function StatusBadge({ status }: { status: JobStatus }) {
  const t = useT();
  return (
    <span data-status={status} className={`inline-block rounded px-2 py-0.5 text-xs font-medium ${COLORS[status]}`}>
      {t(`status.${status}`)}
    </span>
  );
}
