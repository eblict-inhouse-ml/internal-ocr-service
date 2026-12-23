import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";

import { apiError, mockApi } from "@/test/helpers";

import { UsersAdmin } from "./UsersAdmin";

const USERS = [
  { id: "u1", username: "root", role: "admin", isActive: true, createdAt: "2026-11-01T00:00:00Z", passwordChangedAt: "2026-11-01T00:00:00Z" },
  { id: "u2", username: "bob", role: "user", isActive: true, createdAt: "2026-11-02T00:00:00Z", passwordChangedAt: "2026-11-02T00:00:00Z" },
];
const rowOf = (name: string) => screen.getByText(name).closest("tr")!;
const bodyOf = (c: { body?: BodyInit | null }) => JSON.parse(c.body as string);

describe("UsersAdmin", () => {
  it("creates a user and reloads the list", async () => {
    const calls = mockApi({ "GET /api/web/admin/users": USERS, "POST /api/web/admin/users": { id: "u3" } });
    render(<UsersAdmin />);
    await screen.findByText("bob");
    await userEvent.type(screen.getByLabelText("Username"), "carol");
    await userEvent.type(screen.getByLabelText("Password"), "a long passphrase here");
    await userEvent.selectOptions(screen.getByLabelText("Role"), "admin");
    await userEvent.click(screen.getByRole("button", { name: "Create user" }));
    expect(await screen.findByRole("status")).toHaveTextContent("Saved.");
    const post = calls.find((c) => c.method === "POST" && c.url === "/api/web/admin/users")!;
    expect(bodyOf(post)).toEqual({ username: "carol", password: "a long passphrase here", role: "admin" });
    expect(post.headers["X-CSRF-Token"]).toBe("test-csrf");
    expect(calls.filter((c) => c.url === "/api/web/admin/users" && c.method === "GET")).toHaveLength(2);
    expect(screen.getByLabelText("Username")).toHaveValue("");
  });

  it("shows the weak-password message from the server", async () => {
    mockApi({ "GET /api/web/admin/users": USERS, "POST /api/web/admin/users": () => apiError("WEAK_PASSWORD", 422) });
    render(<UsersAdmin />);
    await screen.findByText("bob");
    await userEvent.type(screen.getByLabelText("Username"), "carol");
    await userEvent.type(screen.getByLabelText("Password"), "password1234");
    await userEvent.click(screen.getByRole("button", { name: "Create user" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("That password is too weak.");
  });

  it("changes a role and disables an account", async () => {
    const calls = mockApi({ "GET /api/web/admin/users": USERS, "PATCH /api/web/admin/users/u2": {} });
    render(<UsersAdmin />);
    await screen.findByText("bob");
    await userEvent.click(within(rowOf("bob")).getByRole("button", { name: "Make admin" }));
    await userEvent.click(within(rowOf("bob")).getByRole("button", { name: "Disable" }));
    await waitFor(() => expect(calls.filter((c) => c.method === "PATCH")).toHaveLength(2));
    const patches = calls.filter((c) => c.method === "PATCH").map(bodyOf);
    expect(patches).toEqual([{ role: "admin" }, { isActive: false }]);
  });

  it("shows the last-admin error", async () => {
    mockApi({ "GET /api/web/admin/users": USERS, "PATCH /api/web/admin/users/u1": () => apiError("LAST_ADMIN", 409) });
    render(<UsersAdmin />);
    await screen.findByText("root");
    await userEvent.click(within(rowOf("root")).getByRole("button", { name: "Disable" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The last active admin cannot be disabled or demoted.");
  });

  it("resets a password", async () => {
    const calls = mockApi({ "GET /api/web/admin/users": USERS, "POST /api/web/admin/users/u2/password": () => new Response(null, { status: 204 }) });
    render(<UsersAdmin />);
    await screen.findByText("bob");
    await userEvent.click(within(rowOf("bob")).getByRole("button", { name: "Reset password" }));
    await userEvent.type(screen.getByLabelText("New password (bob)"), "another long passphrase");
    await userEvent.click(within(rowOf("bob")).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(calls.some((c) => c.url === "/api/web/admin/users/u2/password")).toBe(true));
    expect(bodyOf(calls.find((c) => c.url.endsWith("/password"))!)).toEqual({ password: "another long passphrase" });
    await waitFor(() => expect(screen.queryByLabelText("New password (bob)")).not.toBeInTheDocument());
  });
});
