"use client";

import { useEffect, useState } from "react";

import { api } from "./api";

/** GET `path` on mount and on `reload()`; state is set from the promise, never synchronously in the effect. */
export function useApiData<T>(path: string) {
  const [state, setState] = useState<{ data: T | null; error: unknown }>({ data: null, error: null });
  const [tick, setTick] = useState(0);

  useEffect(() => {
    let cancelled = false;
    api
      .get<T>(path)
      .then((data) => !cancelled && setState({ data, error: null }))
      .catch((error) => !cancelled && setState((s) => ({ ...s, error })));
    return () => {
      cancelled = true;
    };
  }, [path, tick]);

  return { ...state, reload: () => setTick((n) => n + 1) };
}
