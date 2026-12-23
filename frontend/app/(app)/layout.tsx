"use client";

import { AppShell } from "@/components/AppShell";
import { LanguageProvider } from "@/lib/i18n";
import { SessionProvider } from "@/lib/session";

export default function AppLayout({ children }: { children: React.ReactNode }) {
  return (
    <LanguageProvider>
      <SessionProvider>
        <AppShell>{children}</AppShell>
      </SessionProvider>
    </LanguageProvider>
  );
}
