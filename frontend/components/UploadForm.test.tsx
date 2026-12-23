import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { apiError, mockApi } from "@/test/helpers";

const push = vi.fn();
vi.mock("next/navigation", () => ({ useRouter: () => ({ push, replace: vi.fn() }) }));

import { UploadForm } from "./UploadForm";

const CONFIG = {
  maxPages: 10,
  maxUploadBytes: 5 * 1024 * 1024,
  acceptedTypes: ["application/pdf", "image/png", "image/jpeg", "image/tiff"],
};

function fileOfSize(name: string, type: string, size: number) {
  const f = new File(["x"], name, { type });
  Object.defineProperty(f, "size", { value: size });
  return f;
}

beforeEach(() => push.mockReset());

describe("UploadForm", () => {
  it("shows the limits the backend reports", async () => {
    mockApi({ "GET /api/web/config": CONFIG });
    render(<UploadForm />);
    expect(await screen.findByText("Maximum pages: 10")).toBeInTheDocument();
    expect(screen.getByText("Maximum size: 5 MiB")).toBeInTheDocument();
    expect(screen.getByText("Accepted types: PDF, PNG, JPEG, TIFF")).toBeInTheDocument();
  });

  it("follows a changed limit without any rebuild", async () => {
    mockApi({ "GET /api/web/config": { ...CONFIG, maxPages: 3 } });
    render(<UploadForm />);
    expect(await screen.findByText("Maximum pages: 3")).toBeInTheDocument();
  });

  it("rejects an oversized file locally and sends no upload request", async () => {
    const calls = mockApi({ "GET /api/web/config": CONFIG });
    render(<UploadForm />);
    await screen.findByText("Maximum pages: 10");
    await userEvent.upload(screen.getByTestId("file-input"), fileOfSize("big.pdf", "application/pdf", CONFIG.maxUploadBytes + 1));
    expect(await screen.findByRole("alert")).toHaveTextContent("The file is too large. The maximum is 5 MiB.");
    expect(screen.getByRole("button", { name: "Start OCR" })).toBeDisabled();
    expect(calls.filter((c) => c.method === "POST")).toEqual([]);
  });

  it("rejects an unsupported type locally", async () => {
    const calls = mockApi({ "GET /api/web/config": CONFIG });
    render(<UploadForm />);
    await screen.findByText("Maximum pages: 10");
    await userEvent.upload(screen.getByTestId("file-input"), new File(["x"], "notes.exe", { type: "application/x-msdownload" }), { applyAccept: false });
    expect(await screen.findByRole("alert")).toHaveTextContent("Only PDF, PNG, JPEG and TIFF files are accepted.");
    expect(calls.filter((c) => c.method === "POST")).toEqual([]);
  });

  it("shows the page-limit rejection from the server", async () => {
    mockApi({
      "GET /api/web/config": CONFIG,
      "POST /api/web/jobs": () => apiError("PAGE_LIMIT_EXCEEDED", 422, { pages: 25, maxPages: 10 }),
    });
    render(<UploadForm />);
    await screen.findByText("Maximum pages: 10");
    await userEvent.upload(screen.getByTestId("file-input"), fileOfSize("long.pdf", "application/pdf", 1000));
    await userEvent.click(screen.getByRole("button", { name: "Start OCR" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The document has 25 pages; the maximum is 10.");
    expect(push).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Start OCR" })).toBeEnabled();
  });

  it("uploads one file part with the CSRF token and opens the job", async () => {
    const calls = mockApi({ "GET /api/web/config": CONFIG, "POST /api/web/jobs": { id: "abc-123", status: "processing", pages: 1 } });
    render(<UploadForm />);
    await screen.findByText("Maximum pages: 10");
    await userEvent.upload(screen.getByTestId("file-input"), new File(["png-bytes"], "scan.png", { type: "image/png" }));
    expect(screen.getByText("Selected: scan.png (9 B)")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Start OCR" }));
    await waitFor(() => expect(push).toHaveBeenCalledWith("/jobs/abc-123"));
    const post = calls.find((c) => c.method === "POST" && c.url === "/api/web/jobs")!;
    expect(post.headers["X-CSRF-Token"]).toBe("test-csrf");
    const form = post.body as FormData;
    expect([...form.keys()]).toEqual(["file"]);
    expect((form.get("file") as File).name).toBe("scan.png");
  });
});
