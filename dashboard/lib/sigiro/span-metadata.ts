import { parsePayload, type Span } from "./trace";
import type { TraceConnection } from "./trace-stream";

export function traceStatus(
  root: Span | undefined,
  connection: TraceConnection
) {
  const lifecycle = root ? spanMetadata(root).state : undefined;
  if (lifecycle === "completed") return "Done";
  if (connection === "connected")
    return lifecycle === "running" ? "Live" : "Following";
  if (connection === "paused") return "Recorded";
  return connection === "connecting"
    ? "Connecting"
    : connection === "reconnecting"
      ? "Reconnecting"
      : "Disconnected";
}

export function spanMetadata(span: Span) {
  const parsed = parsePayload(span.row.span_attributes);
  const attributes: Record<string, unknown> =
    parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  const text = (...keys: string[]) => {
    for (const key of keys) {
      const value = attributes[key];
      if (typeof value === "string" && value) return value;
    }
    return undefined;
  };
  const amount = (...keys: string[]) => {
    for (const key of keys) {
      const value = attributes[key];
      if (value === null || value === undefined || value === "") continue;
      if (typeof value !== "number" && typeof value !== "string") continue;
      const number = Number(value);
      if (Number.isFinite(number) && number >= 0) return number;
    }
    return undefined;
  };
  const operation = text("gen_ai.operation.name");
  const model = text("gen_ai.response.model", "gen_ai.request.model");
  const tool = text("gen_ai.tool.name", "tool.name");
  const kind =
    operation === "invoke_agent" || operation === "create_agent"
      ? "agent"
      : tool || operation === "execute_tool"
        ? "tool"
        : model ||
            [
              "chat",
              "text_completion",
              "generate_content",
              "embeddings",
            ].includes(operation ?? "")
          ? "llm"
          : "span";
  return {
    kind,
    model,
    provider: text("gen_ai.provider.name", "gen_ai.system"),
    tool,
    inputTokens: amount(
      "gen_ai.usage.input_tokens",
      "gen_ai.usage.prompt_tokens"
    ),
    outputTokens: amount(
      "gen_ai.usage.output_tokens",
      "gen_ai.usage.completion_tokens"
    ),
    cost: amount("gen_ai.usage.cost_usd", "sigiro.cost.usd"),
    state: text("sigiro.trace.state"),
  };
}

export function traceSummary(spans: Span[]) {
  const metadata = spans.map(spanMetadata);
  const calls = metadata.filter(
    (span) => span.kind === "llm" || span.kind === "tool"
  );
  const costs = calls.flatMap((span) =>
    span.cost === undefined ? [] : [span.cost]
  );
  const tokens = calls.flatMap((span) =>
    [span.inputTokens, span.outputTokens].filter((value) => value !== undefined)
  );
  return {
    cost: costs.length
      ? costs.reduce((total, value) => total + value, 0)
      : undefined,
    tokens: tokens.length
      ? tokens.reduce((total, value) => total + value, 0)
      : undefined,
    llmCalls: metadata.filter((span) => span.kind === "llm").length,
    toolCalls: metadata.filter((span) => span.kind === "tool").length,
    errors: spans.filter((span) => span.error).length,
  };
}

export const costLabel = (value: number | undefined) =>
  value === undefined
    ? "Not recorded"
    : new Intl.NumberFormat("en-US", {
        style: "currency",
        currency: "USD",
        maximumFractionDigits: 4,
      }).format(value);

export const tokenLabel = (value: number | undefined) =>
  value === undefined
    ? "Not recorded"
    : new Intl.NumberFormat("en-US", {
        notation: "compact",
        maximumFractionDigits: 1,
      }).format(value);
