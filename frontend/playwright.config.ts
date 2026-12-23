import { defineConfig } from "@playwright/test";

// Run against the compose "e2e" stack by scripts/e2e.sh (see its header).
// The Playwright version is pinned (exactly) to match the docker image the script uses.
export default defineConfig({
  testDir: "./e2e",
  timeout: 90_000,
  expect: { timeout: 15_000 },
  fullyParallel: false,
  workers: 1,
  retries: 0,
  reporter: [["list"]],
  outputDir: process.env.E2E_OUTPUT_DIR ?? "test-results",
  use: {
    baseURL: process.env.E2E_BASE_URL ?? "https://localhost:18443",
    // Caddy's internal CA is not in the browser's trust store.
    ignoreHTTPSErrors: true,
    launchOptions: { args: ["--no-sandbox"] },
    trace: "off",
  },
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
});
