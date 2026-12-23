"use client";

import { Suspense } from "react";

import { LoginForm } from "@/components/LoginForm";
import { LanguageProvider } from "@/lib/i18n";

export default function LoginPage() {
  return (
    <LanguageProvider>
      <Suspense>
        <LoginForm />
      </Suspense>
    </LanguageProvider>
  );
}
