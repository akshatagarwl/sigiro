"use client";

import { useEffect, useState } from "react";

import { auth, authHeaders, QueryError } from "@/lib/sigiro/query";
import {
  readTraceSnapshot,
  traceEvents,
  type TraceConnection,
  type TraceEvent,
  type TraceSnapshot,
} from "@/lib/sigiro/trace-stream";

function handleTraceEvent(
  event: TraceEvent,
  onSnapshot: (snapshot: TraceSnapshot) => void,
  onConnected: () => void
) {
  if (event.event === "stream-error") {
    const detail = JSON.parse(event.data) as { code?: string };
    if (detail.code === "unauthorized") {
      throw new QueryError(
        401,
        "The trace stream session expired. Sign in again to continue."
      );
    }
    throw new Error("The trace stream query failed.");
  }
  if (event.event === "snapshot") onSnapshot(readTraceSnapshot(event.data));
  if (event.event === "ready" || event.event === "snapshot") onConnected();
}

export function useTraceStream(
  traceId: string,
  enabled: boolean,
  onSnapshot: (snapshot: TraceSnapshot) => void
) {
  const [connection, setConnection] = useState<TraceConnection>("paused");
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (!enabled) {
      setConnection("paused");
      setError(null);
      return;
    }
    const stop = new AbortController();
    let attempt = 0;
    const receive = (snapshot: TraceSnapshot) => {
      attempt = 0;
      onSnapshot(snapshot);
    };
    const connected = () => {
      setConnection("connected");
      setError(null);
    };
    const run = async () => {
      while (!stop.signal.aborted) {
        const request = new AbortController();
        const expired = () =>
          request.abort(new Error("Trace stream stopped responding."));
        let timeout = setTimeout(expired, 25_000);
        const activity = () => {
          clearTimeout(timeout);
          timeout = setTimeout(expired, 25_000);
        };
        let terminal = false;
        try {
          setConnection(attempt ? "reconnecting" : "connecting");
          const response = await fetch(
            `/v1/traces/${encodeURIComponent(traceId)}/stream`,
            {
              credentials: "omit",
              cache: "no-store",
              headers: { ...authHeaders(), accept: "text/event-stream" },
              signal: AbortSignal.any([stop.signal, request.signal]),
            }
          );
          if (!response.ok) {
            throw new QueryError(
              response.status,
              response.status === 404
                ? "This server does not support trace streaming yet."
                : "Trace stream unavailable."
            );
          }
          if (
            !response.body ||
            !response.headers.get("content-type")?.includes("text/event-stream")
          ) {
            throw new Error("The server did not return a trace event stream.");
          }
          for await (const event of traceEvents(response.body, activity)) {
            if (stop.signal.aborted) return;
            handleTraceEvent(event, receive, connected);
          }
        } catch (failure) {
          if (stop.signal.aborted) return;
          terminal =
            failure instanceof QueryError &&
            [401, 403, 404].includes(failure.status);
          if (failure instanceof QueryError && failure.status === 401)
            auth.forget();
          setError(
            failure instanceof Error
              ? failure.message
              : "The trace stream disconnected."
          );
        } finally {
          clearTimeout(timeout);
          request.abort();
        }
        if (stop.signal.aborted) return;
        setConnection(terminal ? "error" : "reconnecting");
        if (terminal) return;
        attempt++;
        await new Promise<void>((resolve) => {
          const finish = () => {
            clearTimeout(timer);
            stop.signal.removeEventListener("abort", finish);
            resolve();
          };
          const timer = setTimeout(
            finish,
            Math.min(15_000, 500 * 2 ** Math.min(attempt, 5))
          );
          stop.signal.addEventListener("abort", finish, { once: true });
        });
      }
    };
    void run();
    return () => stop.abort();
  }, [traceId, enabled, onSnapshot]);
  const status: TraceConnection = enabled ? connection : "paused";
  return { connection: status, error: enabled ? error : null };
}
