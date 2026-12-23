import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { mockApi } from "@/test/helpers";

import { ClientsAdmin } from "./ClientsAdmin";

const CLIENT = {
  id: "c1", clientId: "oc_ABCDEFGHijklmnop", name: "billing", isActive: true,
  ipAllowlist: ["10.20.0.0/16"], rateLimitPerMin: 60, createdAt: "2026-11-02T00:00:00Z", revokedAt: null,
};
const SECRET = "s3cret-value-shown-only-once-0123456789ab";
const bodyOf = (c: { body?: BodyInit | null }) => JSON.parse(c.body as string);

beforeEach(() => {
  vi.stubGlobal("confirm", () => true);
});

describe("ClientsAdmin", () => {
  it("shows the secret once after create, with a warning and copy, and drops it on close", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText } });
    const calls = mockApi({
      "GET /api/web/admin/clients": [CLIENT],
      "POST /api/web/admin/clients": { ...CLIENT, id: "c2", clientId: "oc_NEWNEWNEWNEWnewn", name: "reports", secret: SECRET },
    });
    render(<ClientsAdmin />);
    await screen.findByText("billing");
    await userEvent.type(screen.getByLabelText("Name"), "reports");
    await userEvent.type(screen.getByLabelText("IP allowlist (one CIDR per line)"), "10.0.0.0/8{Enter}192.168.1.0/24");
    await userEvent.type(screen.getByLabelText("Requests per minute"), "30");
    await userEvent.click(screen.getByRole("button", { name: "Create client" }));

    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByTestId("secret")).toHaveTextContent(SECRET);
    expect(within(dialog).getByRole("alert")).toHaveTextContent("shown only once");
    expect(bodyOf(calls.find((c) => c.method === "POST" && c.url === "/api/web/admin/clients")!)).toEqual({
      name: "reports", ipAllowlist: ["10.0.0.0/8", "192.168.1.0/24"], rateLimitPerMin: 30,
    });

    await userEvent.click(within(dialog).getByRole("button", { name: "Copy" }));
    expect(writeText).toHaveBeenCalledWith(SECRET);
    expect(await within(dialog).findByRole("button", { name: "Copied" })).toBeInTheDocument();

    await userEvent.click(within(dialog).getByRole("button", { name: "I have stored it" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(document.body.textContent).not.toContain(SECRET);
  });

  it("never shows a secret for existing clients, and not after a reload", async () => {
    mockApi({ "GET /api/web/admin/clients": [CLIENT] });
    const { unmount } = render(<ClientsAdmin />);
    await screen.findByText("billing");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.queryByTestId("secret")).not.toBeInTheDocument();
    expect(document.body.textContent).not.toContain(SECRET);
    unmount();
    render(<ClientsAdmin />);
    await screen.findByText("billing");
    expect(screen.queryByTestId("secret")).not.toBeInTheDocument();
  });

  it("rotates a secret and shows the new one once", async () => {
    mockApi({ "GET /api/web/admin/clients": [CLIENT], "POST /api/web/admin/clients/c1/rotate": { ...CLIENT, secret: SECRET } });
    render(<ClientsAdmin />);
    await screen.findByText("billing");
    await userEvent.click(screen.getByRole("button", { name: "Rotate secret" }));
    expect(await screen.findByTestId("secret")).toHaveTextContent(SECRET);
    await userEvent.click(screen.getByRole("button", { name: "I have stored it" }));
    expect(screen.queryByTestId("secret")).not.toBeInTheDocument();
  });

  it("revokes only after confirmation", async () => {
    const calls = mockApi({ "GET /api/web/admin/clients": [CLIENT], "POST /api/web/admin/clients/c1/revoke": { ...CLIENT, isActive: false } });
    vi.stubGlobal("confirm", () => false);
    render(<ClientsAdmin />);
    await screen.findByText("billing");
    await userEvent.click(screen.getByRole("button", { name: "Revoke" }));
    expect(calls.some((c) => c.url.endsWith("/revoke"))).toBe(false);

    vi.stubGlobal("confirm", () => true);
    await userEvent.click(screen.getByRole("button", { name: "Revoke" }));
    await waitFor(() => expect(calls.some((c) => c.url === "/api/web/admin/clients/c1/revoke")).toBe(true));
  });

  it("edits the allowlist and rate limit", async () => {
    const calls = mockApi({ "GET /api/web/admin/clients": [CLIENT], "PATCH /api/web/admin/clients/c1": CLIENT });
    render(<ClientsAdmin />);
    await screen.findByText("billing");
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    const box = screen.getAllByLabelText("IP allowlist (one CIDR per line)").at(-1)!;
    await userEvent.clear(box);
    await userEvent.type(box, "172.16.0.0/12");
    const rate = screen.getAllByLabelText("Requests per minute").at(-1)!;
    await userEvent.clear(rate);
    await userEvent.type(rate, "120");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(calls.some((c) => c.method === "PATCH")).toBe(true));
    expect(bodyOf(calls.find((c) => c.method === "PATCH")!)).toEqual({ ipAllowlist: ["172.16.0.0/12"], rateLimitPerMin: 120 });
  });

  it("marks revoked clients and offers no actions for them", async () => {
    mockApi({ "GET /api/web/admin/clients": [{ ...CLIENT, isActive: false, revokedAt: "2026-11-03T00:00:00Z" }] });
    render(<ClientsAdmin />);
    expect(await screen.findByText("Revoked")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Rotate secret" })).not.toBeInTheDocument();
  });
});
