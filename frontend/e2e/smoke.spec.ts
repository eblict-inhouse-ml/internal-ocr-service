import { expect, test, type Page } from "@playwright/test";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

// Mounted by scripts/e2e-test.sh.
const FIXTURES = process.env.E2E_FIXTURES ?? "/fixtures";
const DOCS = process.env.E2E_DOCS ?? "/docs";
const USER = process.env.E2E_ADMIN_USER ?? "e2e-admin";
const PASSWORD = fs.readFileSync(process.env.E2E_ADMIN_PASSWORD_FILE ?? "/run/admin_password", "utf8").trim();
const CA = process.env.E2E_CA_FILE ?? "/ca/root.crt";

test.describe.configure({ mode: "serial" });

test.beforeEach(async ({ context }) => {
  // The whole suite runs under a path prefix (baseURL ends in /intOCR/), so URLs are relative.
  // The UI defaults to Bangla; the suite drives it in English.
  await context.addInitScript(() => window.localStorage.setItem("ocr-lang", "en"));
});

async function signIn(page: Page) {
  await page.goto("login");
  await page.getByLabel("Username").fill(USER);
  await page.getByLabel("Password").fill(PASSWORD);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { name: "Upload a document" })).toBeVisible();
}

async function saveDownload(page: Page, linkName: string) {
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("link", { name: linkName }).click()]);
  const file = path.join(os.tmpdir(), `${Date.now()}-${download.suggestedFilename()}`);
  await download.saveAs(file);
  return { name: download.suggestedFilename(), text: fs.readFileSync(file, "utf8") };
}

test("signed-out visitors are sent to the login page, and bad credentials are refused", async ({ page }) => {
  await page.goto("jobs");
  await expect(page).toHaveURL(/\/login\?next=%2Fjobs$/);
  await page.getByLabel("Username").fill(USER);
  await page.getByLabel("Password").fill("definitely not the password");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.locator('p[role="alert"]')).toContainText("Incorrect username or password.");
  await expect(page).toHaveURL(/\/login/);
});

test("the UI is Bangla by default", async ({ browser }) => {
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  const page = await context.newPage();
  await page.goto("login");
  await expect(page.locator("html")).toHaveAttribute("lang", "bn");
  await expect(page.getByRole("heading", { name: "লগইন" })).toBeVisible();
  await context.close();
});

test("login, upload, live progress, preview, and both downloads", async ({ page }) => {
  // Returning to the page we first asked for.
  await page.goto("jobs");
  await page.getByLabel("Username").fill(USER);
  await page.getByLabel("Password").fill(PASSWORD);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page).toHaveURL(/\/jobs$/);

  await page.goto("");
  await expect(page.getByText("Maximum pages: 20")).toBeVisible();
  await expect(page.getByText("Maximum size: 25 MiB")).toBeVisible();

  await page.getByTestId("file-input").setInputFiles(path.join(FIXTURES, "image.png"));
  await page.getByRole("button", { name: "Start OCR" }).click();
  await expect(page).toHaveURL(/\/jobs\/[0-9a-f-]{36}$/);
  const jobId = page.url().split("/").pop()!;

  // Status arrives over the live stream and ends at Completed.
  await expect(page.getByText("Completed", { exact: true })).toBeVisible();
  await expect(page.getByTestId("preview")).toContainText("OCR result for TRACE");

  const txt = await saveDownload(page, "Download TXT");
  expect(txt.name).toBe("image.txt");
  expect(txt.text).toMatch(/^OCR result for TRACE\d+ as txt/);
  const docx = await saveDownload(page, "Download DOCX");
  expect(docx.name).toBe("image.docx");
  expect(docx.text).toMatch(/^OCR result for TRACE\d+ as docx/);

  // This job is in the history.
  await page.goto("jobs");
  await expect(page.locator(`a[href$="/jobs/${jobId}"]`)).toHaveText("image.png");
});

test("a 21-page PDF is refused with the page-limit message", async ({ page }) => {
  await signIn(page);
  await page.getByTestId("file-input").setInputFiles(path.join(FIXTURES, "pdf-21-pages.pdf"));
  await page.getByRole("button", { name: "Start OCR" }).click();
  await expect(page.locator('p[role="alert"]')).toContainText("The document has 21 pages; the maximum is 20.");
  await expect(page.getByRole("heading", { name: "Upload a document" })).toBeVisible();
});

test("an admin creates a machine client, sees the secret once, and the signed API works", async ({ page }) => {
  await signIn(page);
  const name = `e2e-billing-${Date.now()}`;
  await page.getByRole("link", { name: "API clients" }).click();
  await page.getByLabel("Name").fill(name);
  await page.getByRole("button", { name: "Create client" }).click();

  const dialog = page.getByRole("dialog");
  await expect(dialog.locator('p[role="alert"]')).toContainText("shown only once");
  const secret = (await dialog.getByTestId("secret").textContent())!.trim();
  expect(secret).toHaveLength(43);
  await dialog.getByRole("button", { name: "I have stored it" }).click();
  await expect(dialog).toBeHidden();

  const clientId = (await page.locator("article", { hasText: name }).locator("code").textContent())!.trim();
  expect(clientId).toMatch(/^oc_[A-Za-z0-9]{16}$/);

  // The secret is not shown again, not even after a reload.
  await page.reload();
  await expect(page.getByText(name)).toBeVisible();
  expect(await page.content()).not.toContain(secret);

  // Run the Python example from docs/machine-api.md against the live stack.
  const doc = fs.readFileSync(path.join(DOCS, "machine-api.md"), "utf8");
  const example = /```python\n([\s\S]*?)\n```/.exec(doc)![1]!;
  const script = path.join(os.tmpdir(), "machine-api-example.py");
  fs.writeFileSync(script, example);
  const out = execFileSync("python3", ["-I", script], {
    env: {
      PATH: process.env.PATH,
      OCR_BASE_URL: process.env.E2E_BASE_URL ?? "https://localhost:18443",
      OCR_CLIENT_ID: clientId,
      OCR_CLIENT_SECRET: secret,
      OCR_FILE: path.join(FIXTURES, "image.png"),
      SSL_CERT_FILE: CA,
    },
    encoding: "utf8",
    timeout: 60_000,
  });
  expect(out).toMatch(/RESULT: OCR result for TRACE\d+ as txt/);

  // The audit log shows the machine client's submission and download.
  await page.getByRole("link", { name: "Audit log" }).click();
  for (const action of ["job.submit", "job.download"]) {
    await page.getByLabel("Action").selectOption(action);
    await page.getByRole("button", { name: "Filter" }).click();
    const rows = page.getByRole("row").filter({ hasText: action }).filter({ hasText: clientId });
    await expect(rows).toHaveCount(1);
  }
});

test("a signed-in user can sign out, and the old session is dead", async ({ page, context }) => {
  await signIn(page);
  const before = await context.cookies();
  expect(before.find((c) => c.name === "__Host-ocr_session")).toMatchObject({ httpOnly: true, secure: true, sameSite: "Strict" });
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page).toHaveURL(/\/login$/);
  await page.goto("jobs");
  await expect(page).toHaveURL(/\/login\?next=/);
});
