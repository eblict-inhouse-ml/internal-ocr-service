"use client";

import { createContext, useCallback, useContext, useEffect, useMemo, useState } from "react";

import { api, resetCsrfToken } from "./api";
import { withBase } from "./base";
import type { Role, SessionInfo } from "./types";

export interface Me {
  id: string;
  username: string;
  role: Role;
}

interface SessionContext {
  /** `undefined` while loading; `null` when signed out. */
  me: Me | null | undefined;
  logout: () => Promise<void>;
}

const Ctx = createContext<SessionContext>({ me: undefined, logout: async () => {} });

/** Loads the signed-in user once. Nothing session-related is kept in browser storage. */
export function SessionProvider({ children, initial }: { children: React.ReactNode; initial?: Me | null }) {
  const [me, setMe] = useState<Me | null | undefined>(initial);

  useEffect(() => {
    if (initial !== undefined) return;
    let cancelled = false;
    api
      .get<SessionInfo>("/api/web/session")
      .then((s) => !cancelled && setMe(s.user))
      .catch(() => !cancelled && setMe(null));
    return () => {
      cancelled = true;
    };
  }, [initial]);

  const logout = useCallback(async () => {
    try {
      await api.post("/api/web/auth/logout");
    } finally {
      resetCsrfToken();
      setMe(null);
      window.location.href = new URL(withBase("/login"), window.location.origin).toString();
    }
  }, []);

  const value = useMemo(() => ({ me, logout }), [me, logout]);
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

export function useSession(): SessionContext {
  return useContext(Ctx);
}
