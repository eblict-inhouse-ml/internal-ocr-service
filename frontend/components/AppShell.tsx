"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";

import { useLang, useT, type TextKey } from "@/lib/i18n";
import { useSession } from "@/lib/session";

const USER_LINKS: { href: string; label: TextKey }[] = [
  { href: "/", label: "nav.upload" },
  { href: "/jobs", label: "nav.jobs" },
];
const ADMIN_LINKS: { href: string; label: TextKey }[] = [
  { href: "/admin/users", label: "nav.users" },
  { href: "/admin/clients", label: "nav.clients" },
  { href: "/admin/webhooks", label: "nav.webhooks" },
  { href: "/admin/audit", label: "nav.audit" },
];

/** Header navigation: admin links exist only for admins. */
export function AppShell({ children }: { children: React.ReactNode }) {
  const t = useT();
  const { lang, setLang } = useLang();
  const { me, logout } = useSession();
  const pathname = usePathname();
  const links = me?.role === "admin" ? [...USER_LINKS, ...ADMIN_LINKS] : USER_LINKS;

  return (
    <div className="min-h-screen">
      <header className="border-b border-slate-200 bg-white">
        <div className="mx-auto flex max-w-6xl flex-wrap items-center gap-x-6 gap-y-2 px-4 py-3">
          <span className="font-semibold text-slate-900">{t("app.title")}</span>
          <nav aria-label="Main" className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
            {links.map((l) => (
              <Link
                key={l.href}
                href={l.href}
                aria-current={pathname === l.href ? "page" : undefined}
                className="text-slate-600 hover:text-slate-900 aria-[current=page]:font-semibold aria-[current=page]:text-slate-900"
              >
                {t(l.label)}
              </Link>
            ))}
          </nav>
          <div className="ml-auto flex items-center gap-3 text-sm">
            <button type="button" onClick={() => setLang(lang === "bn" ? "en" : "bn")} className="text-slate-600 hover:text-slate-900">
              {t("lang.toggle")}
            </button>
            {me ? (
              <>
                <span className="text-slate-500">{me.username}</span>
                <button type="button" onClick={() => void logout()} className="rounded border border-slate-300 px-2 py-1 hover:bg-slate-100">
                  {t("nav.logout")}
                </button>
              </>
            ) : null}
          </div>
        </div>
      </header>
      <main className="mx-auto max-w-6xl px-4 py-6">{children}</main>
    </div>
  );
}
