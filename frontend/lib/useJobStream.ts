"use client";

import { useEffect, useState } from "react";

import { api } from "./api";
import { withBase } from "./base";
import type { Job } from "./types";

export type StreamMode = "live" | "reconnecting" | "polling";

export interface StreamOptions {
  /** Test seam: how the EventSource is created. */
  makeSource?: (url: string) => EventSource;
  /** Waits before each reconnect attempt; once exhausted, the hook polls instead. */
  backoffMs?: number[];
  pollMs?: number;
}

const DEFAULT_BACKOFF = [1000, 2000, 4000, 8000, 15000];
const TERMINAL = new Set(["completed", "failed"]);

/**
 * Follows a job: the current state first (so a missing job is reported at
 * once), then `EventSource` updates with backoff reconnects, then periodic
 * polling if the stream will not stay up.
 */
export function useJobStream(id: string, options: StreamOptions = {}) {
  const [job, setJob] = useState<Job | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [mode, setMode] = useState<StreamMode>("live");
  const { makeSource, backoffMs = DEFAULT_BACKOFF, pollMs = 3000 } = options;

  useEffect(() => {
    let closed = false;
    let finished = false;
    let source: EventSource | null = null;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let attempt = 0;
    const url = `/api/web/jobs/${encodeURIComponent(id)}`;

    const stop = () => {
      finished = true;
      source?.close();
      clearTimeout(timer);
    };
    const apply = (next: Job) => {
      if (closed) return;
      setJob(next);
      if (TERMINAL.has(next.status)) stop();
    };
    const poll = async () => {
      if (closed || finished) return;
      try {
        apply(await api.get<Job>(url));
      } catch (err) {
        if (!closed) setError(err);
      }
      if (!closed && !finished) timer = setTimeout(() => void poll(), pollMs);
    };
    const connect = () => {
      if (closed || finished) return;
      source = (makeSource ?? ((u) => new EventSource(u)))(withBase(`${url}/events`));
      source.onmessage = (ev: MessageEvent<string>) => {
        attempt = 0;
        setMode("live");
        try {
          apply(JSON.parse(ev.data) as Job);
        } catch {
          // A malformed event is ignored; the next one carries the full state.
        }
      };
      source.onerror = () => {
        source?.close();
        if (closed || finished) return;
        if (attempt >= backoffMs.length) {
          setMode("polling");
          void poll();
          return;
        }
        setMode("reconnecting");
        timer = setTimeout(connect, backoffMs[attempt++]);
      };
    };

    api
      .get<Job>(url)
      .then((first) => {
        if (closed) return;
        apply(first);
        if (!TERMINAL.has(first.status)) connect();
      })
      .catch((err) => !closed && setError(err));

    return () => {
      closed = true;
      stop();
    };
  }, [id, makeSource, backoffMs, pollMs]);

  return { job, error, mode };
}
