import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { mockApi, type RecordedCall } from "@/test/helpers";
import { SessionProvider, type Me } from "@/lib/session";

import { AdminGuard } from "./AdminGuard";
import { AuditAdmin } from "./AuditAdmin";
import { WebhooksAdmin } from "./WebhooksAdmin";

const entry = (id: number, extra = {}) => ({
  id, at: "2026-11-04T10:00:00Z", actorKind: "user", actorId: "u1", action: "client.revoke",
  targetKind: "client", targetId: "oc_ABCDEFGHijklmnop", sourceIp: "10.0.0.9", outcome: "success", details: {}, ...extra,
});

function guarded(me: Me | null, child: React.ReactNode) {
  return render(
    <SessionProvider initial={me}>
      <AdminGuard>{child}</AdminGuard>
    </SessionProvider>,
  );
}

describe("AdminGuard", () => {
  it("shows not-authorized to a non-admin and makes no admin request", async () => {
    const calls = mockApi({ "GET /api/web/admin/audit": { entries: [], nextCursor: null } });
    guarded({ id: "1", username: "alice", role: "user" }, <AuditAdmin />);
    expect(screen.getByRole("alert")).toHaveTextContent("Not authorized");
    expect(screen.queryByText("Audit log")).not.toBeInTheDocument();
    await new Promise((r) => setTimeout(r, 30));
    expect(calls).toEqual([]);
  });

  it("shows not-authorized to a signed-out visitor too", () => {
    mockApi({});
    guarded(null, <WebhooksAdmin />);
    expect(screen.getByRole("alert")).toHaveTextContent("Not authorized");
  });

  it("renders the page for an admin", async () => {
    mockApi({ "GET /api/web/admin/audit": { entries: [entry(1)], nextCursor: null } });
    guarded({ id: "2", username: "root", role: "admin" }, <AuditAdmin />);
    expect(await screen.findByText("client.revoke")).toBeInTheDocument();
  });
});

describe("AuditAdmin", () => {
  it("filters by action, actor and time range, and pages with a cursor", async () => {
    const calls = mockApi({
      "GET /api/web/admin/audit": (c: RecordedCall) =>
        c.url.includes("cursor=40")
          ? { entries: [entry(39), entry(38)], nextCursor: null }
          : { entries: [entry(41), entry(40)], nextCursor: 40 },
    });
    render(<AuditAdmin />);
    await waitFor(() => expect(screen.getAllByRole("row")).toHaveLength(3)); // header + 2

    await userEvent.selectOptions(screen.getByLabelText("Action"), "client.revoke");
    await userEvent.type(screen.getByLabelText("Actor ID"), " u1 ");
    await userEvent.type(screen.getByLabelText("From"), "2026-11-01T00:00");
    await userEvent.click(screen.getByRole("button", { name: "Filter" }));
    await waitFor(() => expect(new URL(calls.at(-1)!.url, "http://x").searchParams.get("action")).toBe("client.revoke"));

    const filtered = new URL(calls.at(-1)!.url, "http://x").searchParams;
    expect(filtered.get("action")).toBe("client.revoke");
    expect(filtered.get("actor")).toBe("u1");
    expect(filtered.get("from")).toBe(new Date("2026-11-01T00:00").toISOString()); // local time -> UTC
    expect(filtered.get("to")).toBeNull();
    expect(filtered.get("cursor")).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Load more" }));
    await waitFor(() => expect(screen.getAllByRole("row")).toHaveLength(5)); // header + 4
    expect(new URL(calls.at(-1)!.url, "http://x").searchParams.get("cursor")).toBe("40");
    expect(new URL(calls.at(-1)!.url, "http://x").searchParams.get("action")).toBe("client.revoke");
    expect(screen.queryByRole("button", { name: "Load more" })).not.toBeInTheDocument();
  });

  it("says when nothing matches", async () => {
    mockApi({ "GET /api/web/admin/audit": { entries: [], nextCursor: null } });
    render(<AuditAdmin />);
    expect(await screen.findByText("No matching entries.")).toBeInTheDocument();
  });
});

describe("WebhooksAdmin", () => {
  it("lists deliveries with status, attempts, last response and last error", async () => {
    mockApi({
      "GET /api/web/admin/webhook-deliveries": {
        enabled: true,
        snapshot: {
          fetchedAt: "2026-11-04T10:00:00Z", error: null,
          deliveries: [{ eventId: "evt-dead", status: "EXHAUSTED", attemptCount: 8, lastResponseStatus: 503, lastError: "connection refused" }],
        },
      },
    });
    render(<WebhooksAdmin />);
    const row = (await screen.findByText("evt-dead")).closest("tr")!;
    for (const cell of ["EXHAUSTED", "8", "503", "connection refused"]) expect(row).toHaveTextContent(cell);
  });

  it("explains when webhooks are off and when the last refresh failed", async () => {
    mockApi({ "GET /api/web/admin/webhook-deliveries": { enabled: false, snapshot: null } });
    const { unmount } = render(<WebhooksAdmin />);
    expect(await screen.findByText("Webhooks are disabled on this server.")).toBeInTheDocument();
    unmount();
    mockApi({ "GET /api/web/admin/webhook-deliveries": { enabled: true, snapshot: { fetchedAt: "2026-11-04T10:00:00Z", error: "GATEWAY_UNAVAILABLE", deliveries: [] } } });
    render(<WebhooksAdmin />);
    expect(await screen.findByRole("alert")).toHaveTextContent("showing the previous list");
  });
});
