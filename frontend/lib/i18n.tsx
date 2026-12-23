"use client";

import { createContext, useCallback, useContext, useMemo, useSyncExternalStore } from "react";

import type { Lang } from "./messages";

const DICT = {
  "app.title": { en: "OCR Service", bn: "ওসিআর সেবা" },
  "lang.toggle": { en: "বাংলা", bn: "English" },
  "common.loading": { en: "Loading…", bn: "লোড হচ্ছে…" },
  "common.cancel": { en: "Cancel", bn: "বাতিল" },
  "common.save": { en: "Save", bn: "সংরক্ষণ" },
  "common.saved": { en: "Saved.", bn: "সংরক্ষিত হয়েছে।" },
  "common.retry": { en: "Try again", bn: "আবার চেষ্টা করুন" },
  "common.yes": { en: "Yes", bn: "হ্যাঁ" },
  "common.no": { en: "No", bn: "না" },
  "nav.upload": { en: "Upload", bn: "আপলোড" },
  "nav.jobs": { en: "My jobs", bn: "আমার কাজ" },
  "nav.users": { en: "Users", bn: "ব্যবহারকারী" },
  "nav.clients": { en: "API clients", bn: "এপিআই ক্লায়েন্ট" },
  "nav.webhooks": { en: "Webhooks", bn: "ওয়েবহুক" },
  "nav.audit": { en: "Audit log", bn: "অডিট লগ" },
  "nav.logout": { en: "Sign out", bn: "লগআউট" },
  "login.title": { en: "Sign in", bn: "লগইন" },
  "login.username": { en: "Username", bn: "ব্যবহারকারীর নাম" },
  "login.password": { en: "Password", bn: "পাসওয়ার্ড" },
  "login.submit": { en: "Sign in", bn: "প্রবেশ করুন" },
  "login.busy": { en: "Signing in…", bn: "প্রবেশ করা হচ্ছে…" },
  "upload.title": { en: "Upload a document", bn: "নথি আপলোড করুন" },
  "upload.maxPages": { en: "Maximum pages: {n}", bn: "সর্বোচ্চ পৃষ্ঠা: {n}" },
  "upload.maxSize": { en: "Maximum size: {size}", bn: "সর্বোচ্চ আকার: {size}" },
  "upload.types": { en: "Accepted types: {types}", bn: "গ্রহণযোগ্য ধরন: {types}" },
  "upload.drop": {
    en: "Drag a file here, or choose one",
    bn: "এখানে ফাইল টেনে আনুন, অথবা বাছাই করুন",
  },
  "upload.choose": { en: "Choose file", bn: "ফাইল বাছাই করুন" },
  "upload.selected": { en: "Selected: {name} ({size})", bn: "নির্বাচিত: {name} ({size})" },
  "upload.submit": { en: "Start OCR", bn: "ওসিআর শুরু করুন" },
  "upload.busy": { en: "Uploading…", bn: "আপলোড হচ্ছে…" },
  "jobs.title": { en: "My jobs", bn: "আমার কাজ" },
  "jobs.file": { en: "File", bn: "ফাইল" },
  "jobs.pages": { en: "Pages", bn: "পৃষ্ঠা" },
  "jobs.status": { en: "Status", bn: "অবস্থা" },
  "jobs.created": { en: "Created", bn: "তৈরি" },
  "jobs.empty": { en: "No jobs yet.", bn: "এখনো কোনো কাজ নেই।" },
  "jobs.more": { en: "Load more", bn: "আরও দেখুন" },
  "status.submitting": { en: "Submitting", bn: "জমা হচ্ছে" },
  "status.processing": { en: "Processing", bn: "প্রক্রিয়াধীন" },
  "status.queued": { en: "Queued", bn: "সারিতে আছে" },
  "status.completed": { en: "Completed", bn: "সম্পন্ন" },
  "status.failed": { en: "Failed", bn: "ব্যর্থ" },
  "job.title": { en: "Job", bn: "কাজ" },
  "job.progress": { en: "{done} / {total} pages", bn: "{done} / {total} পৃষ্ঠা" },
  "job.preview": { en: "Result preview", bn: "ফলাফলের পূর্বরূপ" },
  "job.downloadTxt": { en: "Download TXT", bn: "TXT ডাউনলোড" },
  "job.downloadDocx": { en: "Download DOCX", bn: "DOCX ডাউনলোড" },
  "job.reconnecting": { en: "Reconnecting…", bn: "আবার সংযোগ হচ্ছে…" },
  "job.polling": {
    en: "Live updates are unavailable; this page refreshes periodically.",
    bn: "লাইভ আপডেট পাওয়া যাচ্ছে না; পাতাটি নির্দিষ্ট সময় পরপর হালনাগাদ হচ্ছে।",
  },
  "job.back": { en: "All jobs", bn: "সব কাজ" },
  "role.admin": { en: "Admin", bn: "অ্যাডমিন" },
  "role.user": { en: "User", bn: "ব্যবহারকারী" },
  "users.title": { en: "Users", bn: "ব্যবহারকারী" },
  "users.username": { en: "Username", bn: "ব্যবহারকারীর নাম" },
  "users.role": { en: "Role", bn: "ভূমিকা" },
  "users.active": { en: "Active", bn: "সক্রিয়" },
  "users.password": { en: "Password", bn: "পাসওয়ার্ড" },
  "users.create": { en: "Create user", bn: "ব্যবহারকারী তৈরি করুন" },
  "users.reset": { en: "Reset password", bn: "পাসওয়ার্ড রিসেট" },
  "users.newPassword": { en: "New password", bn: "নতুন পাসওয়ার্ড" },
  "users.disable": { en: "Disable", bn: "নিষ্ক্রিয় করুন" },
  "users.enable": { en: "Enable", bn: "সক্রিয় করুন" },
  "users.makeAdmin": { en: "Make admin", bn: "অ্যাডমিন করুন" },
  "users.makeUser": { en: "Make user", bn: "সাধারণ করুন" },
  "clients.title": { en: "API clients", bn: "এপিআই ক্লায়েন্ট" },
  "clients.name": { en: "Name", bn: "নাম" },
  "clients.clientId": { en: "Client ID", bn: "ক্লায়েন্ট আইডি" },
  "clients.rate": { en: "Requests per minute", bn: "প্রতি মিনিটে অনুরোধ" },
  "clients.allowlist": { en: "IP allowlist (one CIDR per line)", bn: "অনুমোদিত আইপি (প্রতি লাইনে একটি CIDR)" },
  "clients.create": { en: "Create client", bn: "ক্লায়েন্ট তৈরি করুন" },
  "clients.secretTitle": { en: "Client secret", bn: "ক্লায়েন্ট সিক্রেট" },
  "clients.secretWarn": {
    en: "This secret is shown only once. Copy it now and store it safely; it cannot be shown again.",
    bn: "এই সিক্রেট শুধু একবারই দেখানো হচ্ছে। এখনই কপি করে নিরাপদে রাখুন; এটি আর দেখা যাবে না।",
  },
  "clients.copy": { en: "Copy", bn: "কপি" },
  "clients.copied": { en: "Copied", bn: "কপি হয়েছে" },
  "clients.done": { en: "I have stored it", bn: "আমি সংরক্ষণ করেছি" },
  "clients.rotate": { en: "Rotate secret", bn: "সিক্রেট পরিবর্তন" },
  "clients.revoke": { en: "Revoke", bn: "বাতিল করুন" },
  "clients.revoked": { en: "Revoked", bn: "বাতিল" },
  "clients.edit": { en: "Edit", bn: "সম্পাদনা" },
  "clients.confirmRevoke": { en: "Revoke this client? Its requests will fail immediately.", bn: "ক্লায়েন্টটি বাতিল করবেন? এর সব অনুরোধ তখনই ব্যর্থ হবে।" },
  "clients.confirmRotate": { en: "Rotate the secret? The old one keeps working for a grace period.", bn: "সিক্রেট পরিবর্তন করবেন? পুরোনোটি কিছু সময় কাজ করবে।" },
  "webhooks.title": { en: "Webhook deliveries", bn: "ওয়েবহুক ডেলিভারি" },
  "webhooks.disabled": { en: "Webhooks are disabled on this server.", bn: "এই সার্ভারে ওয়েবহুক বন্ধ আছে।" },
  "webhooks.empty": { en: "No deliveries listed yet.", bn: "এখনো কোনো ডেলিভারি নেই।" },
  "webhooks.event": { en: "Event", bn: "ইভেন্ট" },
  "webhooks.status": { en: "Status", bn: "অবস্থা" },
  "webhooks.attempts": { en: "Attempts", bn: "চেষ্টা" },
  "webhooks.lastResponse": { en: "Last response", bn: "শেষ সাড়া" },
  "webhooks.lastError": { en: "Last error", bn: "শেষ ত্রুটি" },
  "webhooks.fetched": { en: "Updated {time}", bn: "হালনাগাদ: {time}" },
  "webhooks.pollError": { en: "The latest refresh failed; showing the previous list.", bn: "শেষ হালনাগাদ ব্যর্থ হয়েছে; আগের তালিকা দেখানো হচ্ছে।" },
  "audit.title": { en: "Audit log", bn: "অডিট লগ" },
  "audit.action": { en: "Action", bn: "কাজ" },
  "audit.anyAction": { en: "Any action", bn: "যেকোনো কাজ" },
  "audit.actor": { en: "Actor ID", bn: "কর্তার আইডি" },
  "audit.from": { en: "From", bn: "থেকে" },
  "audit.to": { en: "To", bn: "পর্যন্ত" },
  "audit.filter": { en: "Filter", bn: "ছাঁকনি" },
  "audit.time": { en: "Time", bn: "সময়" },
  "audit.target": { en: "Target", bn: "লক্ষ্য" },
  "audit.outcome": { en: "Outcome", bn: "ফলাফল" },
  "audit.ip": { en: "Address", bn: "ঠিকানা" },
  "audit.empty": { en: "No matching entries.", bn: "কোনো মিল পাওয়া যায়নি।" },
  "notAuthorized.title": { en: "Not authorized", bn: "অনুমতি নেই" },
  "notAuthorized.body": { en: "You do not have access to this page.", bn: "এই পাতায় যাওয়ার অনুমতি আপনার নেই।" },
} as const;

export type TextKey = keyof typeof DICT;
type Vars = Record<string, string | number>;
export type Translate = (key: TextKey, vars?: Vars) => string;

export function translate(lang: Lang, key: TextKey, vars?: Vars): string {
  const raw: string = DICT[key][lang];
  return vars ? raw.replace(/\{(\w+)\}/g, (m, name: string) => String(vars[name] ?? m)) : raw;
}

interface LangContext {
  lang: Lang;
  setLang: (lang: Lang) => void;
}

// Without a provider (unit tests), the language is English.
const Ctx = createContext<LangContext>({ lang: "en", setLang: () => {} });

const STORAGE_KEY = "ocr-lang";
const DEFAULT_LANG: Lang = "bn";
const listeners = new Set<() => void>();
/** Set when the user toggles, so the choice holds even if storage is blocked. */
let chosen: Lang | null = null;

function readStoredLang(): Lang {
  if (chosen) return chosen;
  try {
    const saved = window.localStorage.getItem(STORAGE_KEY);
    return saved === "bn" || saved === "en" ? saved : DEFAULT_LANG;
  } catch {
    return DEFAULT_LANG; // storage blocked
  }
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  window.addEventListener("storage", listener);
  return () => {
    listeners.delete(listener);
    window.removeEventListener("storage", listener);
  };
}

/** The language preference lives in localStorage; it is a convenience, never required. */
export function LanguageProvider({ children }: { children: React.ReactNode }) {
  const lang = useSyncExternalStore(subscribe, readStoredLang, () => DEFAULT_LANG);

  const setLang = useCallback((next: Lang) => {
    chosen = next;
    try {
      window.localStorage.setItem(STORAGE_KEY, next);
    } catch {
      // Not persisted; the choice lasts until reload.
    }
    listeners.forEach((l) => l());
  }, []);

  const value = useMemo(() => ({ lang, setLang }), [lang, setLang]);
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

export function useLang(): LangContext {
  return useContext(Ctx);
}

export function useT(): Translate {
  const { lang } = useLang();
  return useCallback((key, vars) => translate(lang, key, vars), [lang]);
}

export function formatTime(iso: string, lang: Lang): string {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString(lang === "bn" ? "bn-BD" : "en-GB");
}
