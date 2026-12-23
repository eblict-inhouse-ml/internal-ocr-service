import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { job, mockApi, type RecordedCall } from "@/test/helpers";

import { JobList } from "./JobList";

const range = (from: number, to: number) =>
  Array.from({ length: to - from }, (_, i) => job({ id: `j${from + i}`, filename: `doc-${from + i}.pdf`, status: from + i % 2 === 0 ? "completed" : "failed" }));

describe("JobList", () => {
  it("lists own jobs with status badges and links, and pages with a cursor", async () => {
    const calls = mockApi({
      "GET /api/web/jobs": (c: RecordedCall) =>
        c.url.includes("cursor=CURSOR-2") ? { jobs: range(20, 25), nextCursor: null } : { jobs: range(0, 20), nextCursor: "CURSOR-2" },
    });
    render(<JobList />);
    expect(await screen.findByRole("link", { name: "doc-0.pdf" })).toHaveAttribute("href", "/jobs/j0");
    expect(screen.getAllByRole("row")).toHaveLength(21); // header + 20
    const row = screen.getByRole("link", { name: "doc-1.pdf" }).closest("tr")!;
    expect(within(row).getByText("Failed")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Load more" }));
    expect(await screen.findByRole("link", { name: "doc-24.pdf" })).toBeInTheDocument();
    expect(screen.getAllByRole("row")).toHaveLength(26);
    expect(screen.queryByRole("button", { name: "Load more" })).not.toBeInTheDocument();
    expect(calls.map((c) => c.url)).toEqual(["/api/web/jobs?limit=20", "/api/web/jobs?limit=20&cursor=CURSOR-2"]);
  });

  it("says so when there are no jobs", async () => {
    mockApi({ "GET /api/web/jobs": { jobs: [], nextCursor: null } });
    render(<JobList />);
    expect(await screen.findByText("No jobs yet.")).toBeInTheDocument();
    expect(screen.queryByRole("table")).not.toBeInTheDocument();
  });
});
