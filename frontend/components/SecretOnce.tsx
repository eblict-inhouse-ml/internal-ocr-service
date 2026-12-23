"use client";

import { useState } from "react";

import { useT } from "@/lib/i18n";

/**
 * Shows a machine-client secret exactly once. The secret lives only in the
 * parent's state while this is open; nothing is written to storage, and
 * closing (or reloading) discards it.
 */
export function SecretOnce({ clientId, secret, onClose }: { clientId: string; secret: string; onClose: () => void }) {
  const t = useT();
  const [copied, setCopied] = useState(false);

  async function copy() {
    try {
      await navigator.clipboard.writeText(secret);
      setCopied(true);
    } catch {
      // Clipboard blocked: the secret is selectable in the box below.
    }
  }

  return (
    <div role="dialog" aria-modal="true" aria-labelledby="secret-title" className="fixed inset-0 z-10 flex items-center justify-center bg-slate-900/50 p-4">
      <div className="w-full max-w-lg space-y-3 rounded-lg bg-white p-6 shadow-xl">
        <h2 id="secret-title" className="text-lg font-semibold">
          {t("clients.secretTitle")}
        </h2>
        <p role="alert" className="rounded border border-amber-300 bg-amber-50 p-3 text-sm text-amber-900">
          {t("clients.secretWarn")}
        </p>
        <p className="text-sm text-slate-600">{clientId}</p>
        <code data-testid="secret" className="block rounded bg-slate-100 p-3 text-sm break-all select-all">
          {secret}
        </code>
        <div className="flex justify-end gap-2">
          <button type="button" onClick={() => void copy()} className="rounded border border-slate-300 px-3 py-1.5 text-sm hover:bg-slate-100">
            {copied ? t("clients.copied") : t("clients.copy")}
          </button>
          <button type="button" onClick={onClose} className="rounded bg-slate-900 px-3 py-1.5 text-sm font-medium text-white">
            {t("clients.done")}
          </button>
        </div>
      </div>
    </div>
  );
}
