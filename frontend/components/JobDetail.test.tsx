import { act, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { job, mockApi } from "@/test/helpers";

vi.mock("next/navigation", () => ({ useRouter: () => ({ push: vi.fn() }) }));

import { JobDetail } from "./JobDetail";

class FakeEventSource {
  static instances: FakeEventSource[] = [];
  onmessage: ((ev: MessageEvent<string>) => void) | null = null;
  onerror: (() => void) | null = null;
  closed = false;
  constructor(readonly url: string) {
    FakeEventSource.instances.push(this);
  }
  close() {
    this.closed = true;
  }
  emit(data: unknown) {
    this.onmessage?.(new MessageEvent("message", { data: JSON.stringify(data) }));
  }
  fail() {
    this.onerror?.();
  }
}
const make = (url: string) => new FakeEventSource(url) as unknown as EventSource;
const stream = { makeSource: make, backoffMs: [5, 5], pollMs: 20 };
const last = () => FakeEventSource.instances[FakeEventSource.instances.length - 1]!;

beforeEach(() => {
  FakeEventSource.instances = [];
});
afterEach(() => vi.unstubAllGlobals());

describe("JobDetail", () => {
  it("renders each status in turn, including pages processed, then offers the result", async () => {
    mockApi({
      "GET /api/web/jobs/job-1": job(),
      "GET /api/web/jobs/job-1/result?format=txt": () => new Response("পরীক্ষামূলক ফলাফল", { status: 200 }),
    });
    render(<JobDetail id="job-1" stream={stream} />);
    expect(await screen.findByText("Processing")).toBeInTheDocument();
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    expect(last().url).toBe("/api/web/jobs/job-1/events");

    act(() => last().emit(job({ status: "queued", progress: { totalPages: 12, processedPages: 4, queuedPages: 8, processingPages: 0, estimatedTime: null } })));
    expect(await screen.findByText("Queued")).toBeInTheDocument();
    expect(screen.getByTestId("progress")).toHaveTextContent("4 / 12 pages");

    act(() => last().emit(job({ status: "completed", finishedAt: "2026-11-04T10:05:00Z", progress: { totalPages: 12, processedPages: 12, queuedPages: 0, processingPages: 0, estimatedTime: null } })));
    expect(await screen.findByText("Completed")).toBeInTheDocument();
    expect(screen.getByTestId("progress")).toHaveTextContent("12 / 12 pages");
    expect(await screen.findByTestId("preview")).toHaveTextContent("পরীক্ষামূলক ফলাফল");
    expect(last().closed).toBe(true);

    const txt = screen.getByRole("link", { name: "Download TXT" });
    const docx = screen.getByRole("link", { name: "Download DOCX" });
    expect(txt).toHaveAttribute("href", "/api/web/jobs/job-1/result?format=txt");
    expect(docx).toHaveAttribute("href", "/api/web/jobs/job-1/result?format=docx");
  });

  it("renders markup in OCR text literally and creates no script element", async () => {
    const hostile = '<script>window.__pwned = 1</script><img src=x onerror="window.__pwned = 2"><b>bold</b>';
    mockApi({
      "GET /api/web/jobs/job-1": job({ status: "completed", finishedAt: "2026-11-04T10:05:00Z" }),
      "GET /api/web/jobs/job-1/result?format=txt": () => new Response(hostile, { status: 200 }),
    });
    const { container } = render(<JobDetail id="job-1" stream={stream} />);
    const pre = await screen.findByTestId("preview");
    expect(pre.textContent).toBe(hostile);
    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelector("img")).toBeNull();
    expect(pre.querySelector("b")).toBeNull();
    expect((window as unknown as { __pwned?: number }).__pwned).toBeUndefined();
    expect(FakeEventSource.instances).toHaveLength(0); // already finished: no stream
  });

  it("shows a failed job's error", async () => {
    mockApi({ "GET /api/web/jobs/job-1": job({ status: "failed", error: { code: "GATEWAY_OCR_FAILED", message: "x" } }) });
    render(<JobDetail id="job-1" stream={stream} />);
    expect(await screen.findByText("Failed")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("OCR processing failed.");
    expect(screen.queryByRole("link", { name: "Download TXT" })).not.toBeInTheDocument();
  });

  it("reconnects with backoff and keeps showing updates", async () => {
    mockApi({ "GET /api/web/jobs/job-1": job() });
    render(<JobDetail id="job-1" stream={stream} />);
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(1));
    act(() => last().fail());
    expect(await screen.findByText("Reconnecting…")).toBeInTheDocument();
    await waitFor(() => expect(FakeEventSource.instances).toHaveLength(2));
    act(() => last().emit(job({ status: "queued" })));
    expect(await screen.findByText("Queued")).toBeInTheDocument();
    expect(screen.queryByText("Reconnecting…")).not.toBeInTheDocument();
  });

  it("falls back to polling when the stream will not stay up", async () => {
    let polls = 0;
    mockApi({
      "GET /api/web/jobs/job-1": () => {
        polls += 1;
        return polls < 3 ? job() : job({ status: "completed", finishedAt: "2026-11-04T10:05:00Z" });
      },
      "GET /api/web/jobs/job-1/result?format=txt": () => new Response("done", { status: 200 }),
    });
    render(<JobDetail id="job-1" stream={stream} />);
    for (let i = 0; i < 3; i++) {
      await waitFor(() => expect(FakeEventSource.instances).toHaveLength(i + 1));
      act(() => last().fail());
    }
    expect(await screen.findByText(/refreshes periodically/)).toBeInTheDocument();
    expect(await screen.findByText("Completed")).toBeInTheDocument();
    expect(polls).toBeGreaterThanOrEqual(3);
  });

  it("reports a job that does not exist", async () => {
    const { apiError } = await import("@/test/helpers");
    mockApi({ "GET /api/web/jobs/nope": () => apiError("JOB_NOT_FOUND", 404) });
    render(<JobDetail id="nope" stream={stream} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Job not found.");
    expect(FakeEventSource.instances).toHaveLength(0);
  });
});
