import type { Row } from "./query";

export type TraceConnection =
  | "paused"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "error";

export type TraceSnapshot = { spans: Row[]; truncated: boolean };
export type TraceEvent = { event: string; data: string };

export function parseTraceEvent(frame: string): TraceEvent | null {
  let event = "message";
  const data: string[] = [];
  for (const line of frame.split("\n")) {
    if (line.startsWith("event:")) event = line.slice(6).trimStart();
    if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
  }
  return data.length ? { event, data: data.join("\n") } : null;
}

export async function* traceEvents(
  body: ReadableStream<Uint8Array>,
  onActivity?: () => void
) {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      onActivity?.();
      buffer += decoder.decode(value, { stream: true });
      buffer = buffer.replaceAll("\r\n", "\n");
      if (buffer.length > 16 * 1024 * 1024)
        throw new Error("Trace stream frame exceeds 16 MiB.");
      let boundary;
      while ((boundary = buffer.indexOf("\n\n")) >= 0) {
        const event = parseTraceEvent(buffer.slice(0, boundary));
        buffer = buffer.slice(boundary + 2);
        if (event) yield event;
      }
    }
  } finally {
    try {
      await reader.cancel();
    } finally {
      reader.releaseLock();
    }
  }
}

function isRowValue(value: unknown) {
  return (
    value === null ||
    typeof value === "string" ||
    typeof value === "boolean" ||
    (typeof value === "number" && Number.isFinite(value))
  );
}

export function readTraceSnapshot(data: string): TraceSnapshot {
  const snapshot: unknown = JSON.parse(data);
  if (
    !snapshot ||
    typeof snapshot !== "object" ||
    !("spans" in snapshot) ||
    !("truncated" in snapshot) ||
    !Array.isArray(snapshot.spans) ||
    typeof snapshot.truncated !== "boolean" ||
    snapshot.spans.length > 2000 ||
    snapshot.spans.some(
      (span) =>
        !span ||
        typeof span !== "object" ||
        Array.isArray(span) ||
        typeof span.span_id !== "string" ||
        Object.values(span).some((value) => !isRowValue(value))
    )
  ) {
    throw new Error("Invalid trace snapshot.");
  }
  return snapshot as TraceSnapshot;
}
