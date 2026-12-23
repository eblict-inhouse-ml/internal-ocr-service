"use client";

import { useT } from "@/lib/i18n";
import { useSession } from "@/lib/session";

/** Admin pages render their content only for admins; anyone else sees "not authorized" and no admin request is made. */
export function AdminGuard({ children }: { children: React.ReactNode }) {
  const t = useT();
  const { me } = useSession();
  if (me === undefined) return <p className="text-slate-500">{t("common.loading")}</p>;
  if (me?.role !== "admin") {
    return (
      <section role="alert" className="rounded border border-amber-300 bg-amber-50 p-4">
        <h1 className="text-lg font-semibold">{t("notAuthorized.title")}</h1>
        <p className="mt-1 text-slate-700">{t("notAuthorized.body")}</p>
      </section>
    );
  }
  return <>{children}</>;
}
