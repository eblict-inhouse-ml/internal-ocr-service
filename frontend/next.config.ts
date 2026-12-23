import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  output: "standalone",
  // Served under a path prefix behind the shared gateway (build-time; must match OCR_BASE_PATH).
  basePath: process.env.NEXT_PUBLIC_BASE_PATH || undefined,
  // No `X-Powered-By: Next.js` fingerprint.
  poweredByHeader: false,
  async headers() {
    return [
      {
        // Every response, including static assets. The CSP (which needs a
        // per-request nonce) is added by proxy.ts.
        source: "/:path*",
        headers: [
          { key: "X-Content-Type-Options", value: "nosniff" },
          { key: "Referrer-Policy", value: "strict-origin-when-cross-origin" },
          {
            key: "Permissions-Policy",
            value:
              "camera=(), microphone=(), geolocation=(), payment=(), usb=(), interest-cohort=()",
          },
        ],
      },
    ];
  },
  async rewrites() {
    // Local `next dev` only: in production Caddy routes /api/* to the backend.
    const backend = process.env.DEV_BACKEND_URL;
    return backend ? [{ source: "/api/:path*", destination: `${backend}/api/:path*` }] : [];
  },
};

export default nextConfig;
