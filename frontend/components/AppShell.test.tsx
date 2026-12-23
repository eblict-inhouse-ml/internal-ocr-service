import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

vi.mock("next/navigation", () => ({ usePathname: () => "/" }));

import { SessionProvider, type Me } from "@/lib/session";

import { AppShell } from "./AppShell";

function shell(me: Me | null) {
  return render(
    <SessionProvider initial={me}>
      <AppShell>
        <p>content</p>
      </AppShell>
    </SessionProvider>,
  );
}

describe("AppShell navigation", () => {
  it("hides the admin links from the user role", () => {
    shell({ id: "1", username: "alice", role: "user" });
    const nav = screen.getByRole("navigation", { name: "Main" });
    expect(nav).toHaveTextContent("Upload");
    expect(nav).toHaveTextContent("My jobs");
    for (const admin of ["Users", "API clients", "Webhooks", "Audit log"]) {
      expect(screen.queryByRole("link", { name: admin })).not.toBeInTheDocument();
    }
    expect(screen.getByText("alice")).toBeInTheDocument();
  });

  it("shows every admin link to an admin", () => {
    shell({ id: "2", username: "root", role: "admin" });
    for (const admin of ["Users", "API clients", "Webhooks", "Audit log"]) {
      expect(screen.getByRole("link", { name: admin })).toBeInTheDocument();
    }
    expect(screen.getByRole("link", { name: "Users" })).toHaveAttribute("href", "/admin/users");
  });

  it("shows no user controls while signed out", () => {
    shell(null);
    expect(screen.queryByRole("button", { name: "Sign out" })).not.toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Users" })).not.toBeInTheDocument();
  });
});
