import type { Metadata } from "next";
import localFont from "next/font/local";
import { headers } from "next/headers";

import "./globals.css";

// Self-hosted: the page never contacts a font CDN.
const notoBengali = localFont({
  src: "./fonts/NotoSansBengali-Variable.ttf",
  variable: "--font-bengali",
  display: "swap",
  weight: "100 900",
});

export const metadata: Metadata = {
  title: "OCR Service",
  description: "Internal Bangla OCR service",
};

export default async function RootLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  // Reading the request headers makes every page render per request, so the
  // CSP nonce from proxy.ts reaches Next's own scripts.
  await headers();
  return (
    <html lang="bn" className={notoBengali.variable}>
      <body className="min-h-screen bg-slate-50 text-slate-900 antialiased">{children}</body>
    </html>
  );
}
