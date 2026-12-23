import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { apiError, mockApi } from "@/test/helpers";

const replace = vi.fn();
let search = "";
vi.mock("next/navigation", () => ({
  useRouter: () => ({ replace, push: vi.fn() }),
  useSearchParams: () => new URLSearchParams(search),
}));

import { LoginForm } from "./LoginForm";

async function signIn(password = "pw") {
  await userEvent.type(screen.getByLabelText("Username"), "alice");
  await userEvent.type(screen.getByLabelText("Password"), password);
  await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
}

beforeEach(() => {
  replace.mockReset();
  search = "";
});

describe("LoginForm", () => {
  it("shows the generic message on bad credentials and clears the password", async () => {
    mockApi({ "POST /api/web/auth/login": () => apiError("INVALID_CREDENTIALS", 401) });
    render(<LoginForm />);
    await signIn("wrong");
    expect(await screen.findByRole("alert")).toHaveTextContent("Incorrect username or password.");
    expect(screen.getByLabelText("Password")).toHaveValue("");
    expect(replace).not.toHaveBeenCalled();
  });

  it("shows the lockout message on 429", async () => {
    mockApi({ "POST /api/web/auth/login": () => apiError("RATE_LIMITED", 429) });
    render(<LoginForm />);
    await signIn();
    expect(await screen.findByRole("alert")).toHaveTextContent("Too many attempts");
  });

  it("sends the credentials without needing a session or CSRF token, then goes to the requested page", async () => {
    search = "next=%2Fjobs%2Fabc";
    const calls = mockApi({ "POST /api/web/auth/login": { username: "alice", role: "user" } });
    render(<LoginForm />);
    await signIn("secret-pw");
    await waitFor(() => expect(replace).toHaveBeenCalledWith("/jobs/abc"));
    const login = calls.find((c) => c.url === "/api/web/auth/login")!;
    // Signed out, /api/web/session is a 401, so login must not depend on it.
    expect(login.headers["X-CSRF-Token"]).toBeUndefined();
    expect(calls.map((c) => c.url)).toEqual(["/api/web/auth/login"]);
    expect(JSON.parse(login.body as string)).toEqual({ username: "alice", password: "secret-pw" });
  });

  it("ignores an off-site return target (open redirect)", async () => {
    for (const next of ["https://evil.example", "//evil.example", "/\\evil.example"]) {
      replace.mockReset();
      search = `next=${encodeURIComponent(next)}`;
      mockApi({ "POST /api/web/auth/login": { username: "alice", role: "user" } });
      const { unmount } = render(<LoginForm />);
      await signIn();
      await waitFor(() => expect(replace).toHaveBeenCalledWith("/"));
      unmount();
    }
  });
});
