import assert from "node:assert/strict";
import test from "node:test";

import { build } from "esbuild";

async function bundled(file) {
  const { outputFiles } = await build({
    entryPoints: [new URL(file, import.meta.url).pathname],
    bundle: true,
    platform: "node",
    format: "esm",
    write: false,
  });
  return import(
    `data:text/javascript;base64,${Buffer.from(outputFiles[0].contents).toString("base64")}`
  );
}
const { spanMetadata, traceSummary, traceStatus } = await bundled(
  "../lib/sigiro/span-metadata.ts"
);
const { traceModel } = await bundled("../lib/sigiro/trace.ts");
const { parseTraceEvent, traceEvents, readTraceSnapshot } = await bundled(
  "../lib/sigiro/trace-stream.ts"
);
const span = (attributes = {}, patch = {}) => ({
  id: "0123456789abcdef",
  parent: "",
  name: "measured operation",
  service: "test",
  start: 1000,
  duration: 2000,
  error: false,
  row: { span_attributes: JSON.stringify(attributes) },
  ...patch,
});

test("unknown metrics are absent, not zero or inferred prices", () => {
  const metadata = spanMetadata(
    span({
      "gen_ai.usage.cost": 123,
      "gen_ai.usage.input_tokens": false,
      "gen_ai.usage.output_tokens": "NaN",
    })
  );
  assert.equal(metadata.cost, undefined);
  assert.equal(metadata.inputTokens, undefined);
  assert.equal(metadata.outputTokens, undefined);
  assert.equal(metadata.kind, "span");
  assert.equal(traceSummary([span()]).tokens, undefined);
});

test("recorded call metrics exclude agent rollups and retain recorded zero", () => {
  const spans = [
    span({ "gen_ai.operation.name": "invoke_agent", "sigiro.cost.usd": 100 }),
    span({
      "gen_ai.operation.name": "chat",
      "gen_ai.request.model": "recorded-model",
      "sigiro.cost.usd": "0.2",
      "gen_ai.usage.input_tokens": 3200,
      "gen_ai.usage.output_tokens": 0,
    }),
    span(
      { "gen_ai.tool.name": "search", "sigiro.cost.usd": 0.05 },
      { error: true }
    ),
  ];
  assert.deepEqual(traceSummary(spans), {
    cost: 0.25,
    tokens: 3200,
    llmCalls: 1,
    toolCalls: 1,
    errors: 1,
  });
  assert.equal(spanMetadata(spans[1]).outputTokens, 0);
});

test("Live requires explicit running lifecycle and connected transport", () => {
  const running = span({ "sigiro.trace.state": "running" });
  assert.equal(traceStatus(running, "connected"), "Live");
  assert.equal(traceStatus(running, "paused"), "Recorded");
  assert.equal(traceStatus(running, "reconnecting"), "Reconnecting");
  assert.equal(traceStatus(running, "error"), "Disconnected");
  assert.equal(traceStatus(span(), "connected"), "Following");
  assert.equal(traceStatus(span(), "paused"), "Recorded");
  assert.equal(
    traceStatus(span({ "sigiro.trace.state": "completed" }), "connected"),
    "Done"
  );
});

test("checkpoint snapshots deduplicate span IDs and retain the longest observation", () => {
  const model = traceModel([
    { span_id: "root", duration: 900, start_us: 100 },
    { span_id: "root", duration: 100, start_us: 100 },
    { span_id: "child", parent_span_id: "root", duration: 100, start_us: 200 },
  ]);
  assert.equal(model.spans.length, 2);
  assert.equal(model.byId.get("root").duration, 900);
  assert.equal(model.ordered[1].depth, 1);
  assert.equal(traceModel([]).duration, 1);
});

test("SSE parser ignores comments and joins multiline data", () => {
  assert.equal(parseTraceEvent(": keepalive"), null);
  assert.deepEqual(
    parseTraceEvent('event: snapshot\ndata: {\ndata: "spans": []}'),
    { event: "snapshot", data: '{\n"spans": []}' }
  );
});

test("stream decoder handles byte-split UTF-8, CRLF and multiple events", async () => {
  const bytes = new TextEncoder().encode(
    'event: ready\r\ndata: {}\r\n\r\nevent: snapshot\r\ndata: {"name":"測定"}\r\n\r\n'
  );
  const body = new ReadableStream({
    start(controller) {
      for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
      controller.close();
    },
  });
  const events = [];
  for await (const event of traceEvents(body)) events.push(event);
  assert.deepEqual(
    events.map((event) => event.event),
    ["ready", "snapshot"]
  );
  assert.equal(JSON.parse(events[1].data).name, "測定");
});

test("invalid snapshot envelopes are rejected", () => {
  for (const value of [
    null,
    {},
    { spans: [null], truncated: false },
    { spans: [], truncated: "false" },
    {
      spans: [{ span_id: "id", attributes: { nested: true } }],
      truncated: false,
    },
    {
      spans: Array.from({ length: 2001 }, () => ({ span_id: "id" })),
      truncated: true,
    },
  ])
    assert.throws(() => readTraceSnapshot(JSON.stringify(value)));
  assert.throws(() =>
    readTraceSnapshot(
      '{"spans":[{"span_id":"id","duration":1e400}],"truncated":false}'
    )
  );
  assert.deepEqual(readTraceSnapshot('{"spans":[],"truncated":false}'), {
    spans: [],
    truncated: false,
  });
});
