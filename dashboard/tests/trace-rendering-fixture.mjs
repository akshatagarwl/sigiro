import { randomBytes } from "node:crypto";

export async function traceRenderingFixture(otlpPort) {
  const trace = randomBytes(16).toString("hex");
  const ids = Object.fromEntries(
    ["root", "first", "second", "llmA", "llmB", "toolA", "toolB", "toolC"].map(
      (name) => [name, randomBytes(8).toString("hex")]
    )
  );
  const begin = BigInt(Date.now() - 20_000) * 1_000_000n;
  const attributes = (values) =>
    Object.entries(values).map(([key, value]) => ({
      key,
      value:
        typeof value === "number"
          ? { doubleValue: value }
          : { stringValue: value },
    }));
  function span(
    key,
    parent,
    name,
    offset,
    duration,
    values = {},
    error = false
  ) {
    return {
      traceId: trace,
      spanId: ids[key],
      parentSpanId: ids[parent] ?? "",
      name,
      startTimeUnixNano: String(begin + BigInt(offset) * 1_000_000n),
      endTimeUnixNano: String(begin + BigInt(offset + duration) * 1_000_000n),
      attributes: attributes(values),
      status: error
        ? { code: 2, message: "Synthetic fixture error: lookup unavailable" }
        : { code: 1 },
    };
  }
  const call = (model, input, output, cost) => ({
    "gen_ai.operation.name": "chat",
    "gen_ai.provider.name": "fixture-provider",
    "gen_ai.request.model": model,
    "gen_ai.usage.input_tokens": input,
    "gen_ai.usage.output_tokens": output,
    "sigiro.cost.usd": cost,
    "gen_ai.input.messages": JSON.stringify([
      {
        role: "user",
        content: "Synthetic rendering fixture, not a real model request.",
      },
    ]),
    "gen_ai.output.messages": JSON.stringify([
      {
        role: "assistant",
        content: "Fixture response for inspecting recorded attributes.",
      },
    ]),
  });
  const spans = [
    span("root", "", "Synthetic agent rendering fixture", 0, 7800, {
      "sigiro.trace.state": "completed",
      "gen_ai.operation.name": "invoke_agent",
      "sigiro.cost.usd": 0.0047,
    }),
    span("first", "root", "Research [fixture]", 0, 4000, {
      "gen_ai.operation.name": "invoke_agent",
    }),
    span(
      "llmA",
      "first",
      "Plan request [fixture]",
      100,
      1800,
      call("fixture-model-a", 3200, 350, 0.002)
    ),
    span("toolA", "first", "Search catalog [fixture]", 2000, 800, {
      "gen_ai.tool.name": "search_catalog",
      "sigiro.cost.usd": 0.0002,
    }),
    span(
      "toolB",
      "first",
      "Lookup stock [fixture]",
      2500,
      1300,
      { "gen_ai.tool.name": "lookup_stock" },
      true
    ),
    span("second", "root", "Respond [fixture]", 4200, 3100, {
      "gen_ai.operation.name": "invoke_agent",
    }),
    span(
      "llmB",
      "second",
      "Generate response [fixture]",
      4300,
      2500,
      call("fixture-model-b", 4100, 550, 0.0025)
    ),
    span("toolC", "second", "Format result [fixture]", 6900, 300, {
      "gen_ai.tool.name": "format_result",
    }),
  ];
  const response = await fetch(`http://127.0.0.1:${otlpPort}/v1/traces`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      resourceSpans: [
        {
          resource: {
            attributes: attributes({
              "service.name": "synthetic-rendering-fixture",
              "test.fixture": "true",
            }),
          },
          scopeSpans: [
            { scope: { name: "synthetic-rendering-fixture" }, spans },
          ],
        },
      ],
    }),
  });
  if (!response.ok)
    throw new Error(`Rendering fixture ingest failed: HTTP ${response.status}`);
  return { trace, ...ids };
}
