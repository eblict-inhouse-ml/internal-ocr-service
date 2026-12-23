"use client";

import { ApiError } from "@/lib/api";
import { useLang } from "@/lib/i18n";
import { errorMessage } from "@/lib/messages";

/** An API error (or any failure) as an alert in the user's language. */
export function ErrorNote({ error }: { error: unknown }) {
  const { lang } = useLang();
  if (!error) return null;
  const text = error instanceof ApiError ? error.text(lang) : errorMessage("INTERNAL_ERROR", lang);
  return (
    <p role="alert" className="rounded border border-red-300 bg-red-50 px-3 py-2 text-sm text-red-800">
      {text}
    </p>
  );
}
