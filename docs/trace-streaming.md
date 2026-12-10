# Trace waterfall and live following

The trace workspace uses an accessible, virtualized ui-sdk treegrid with a shared time axis. It includes span search, an error filter, expandable groups with child activity, keyboard navigation and zoom. Selecting a span opens a floating inspector rather than resizing the timeline. On narrow screens, the inspector becomes a bottom sheet. Escape closes it and restores span focus; clicking an outside control dismisses it without stealing that control's focus.

## Trace workspace edge lines

2026-11-22 · user-requested gridlines pass: the first summary column and search-field label establish the shared leading content line, 28px inside the workspace border on desktop and 20px on narrow screens. Column-header text and the heading's leading icon use `--trace-content-inset`; the heading label remains one icon-plus-gap column after it. Search boxes are inset 18px / 10px respectively so their 11px internal label inset meets that line within 1px. These are content-relative insets; include the workspace's 1px border when measuring from its outer edge.

Metric columns retain their own grid. Tree levels retain their existing 18px indentation. Timeline ticks share the timeline's axis, not the name column's text line. The floating inspector keeps its separate 22px outer inset and 18px nested metric-card padding; do not flatten those nested surfaces onto the workspace line. Ragged metric values are not trailing controls. Row heights, typography, colors, radii and interaction contracts are unchanged.

## Design reference and responsive composition

The subsequent composition pass uses affectUI's public guidance at `flohoeller/affectui@e627e5be7698ffd2e2df6962d54875cded8a22dd`: README, CONTRIBUTING, skill/instructions, theming/checklist and public waterfall/run-inspector references. The complete GitHub tree (`truncated: false`) contains **no `DESIGN.md` files**. Pro waterfall/inspector implementations are not public and were neither downloaded nor reconstructed. This is independent Sigiro composition of the existing ui-sdk waterfall, popover, dialog and tabs, not an affectUI installation.

The workspace inherits Sigiro's surface/text/border tokens, uses quieter radii and gives the run name a dedicated heading with a contextual eyebrow. Ordinary distributed traces show duration, loaded spans, loaded services and errors; AI call metrics appear only when recorded LLM/tool calls exist. Amounts retain the recorded-only rules below.

Below 560px of workspace width, each 52px treegrid row stacks its name over its timeline. All rows still share one time axis; duration remains visible in a reserved trailing column. Secondary model/cost annotations are progressively hidden, not removed from the inspector or accessible row label. The timeline no longer imposes a 740px minimum width. The outer trace dialog and stream controls share a 28px inset (16px on mobile), avoiding compounded sheet/body padding. The earlier gridline-only pass above describes its original scope, not these later composition changes.

Installed `@ui-sdk/react@0.1.0-beta.5` identifies upstream as `vercel-labs/ui`, `packages/react`. Existing primitives already cover this implementation; no duplicate reusable component or release is warranted. Upstream contribution policy requires an issue before adding a public component/API. Releases synchronize all six packages through changesets and trusted publishing after a version PR; current repository permissions are pull-only. No SDK publication or Sigiro commit/push occurred.

## Recorded versus live

Opening a trace loads stored spans. **Follow trace** opens a same-origin authenticated SSE connection; **Pause stream** cancels it without discarding spans or resetting search, selection, zoom or collapsed groups.

- **Recorded:** not following. This does not mean the trace has completed.
- **Following:** connected, but the producer has not explicitly reported a running/completed lifecycle.
- **Live:** connected and the root span's latest recorded `sigiro.trace.state` is `running`.
- **Done:** the root explicitly reports `sigiro.trace.state=completed`.
- **Connecting / Reconnecting / Disconnected:** transport states, not trace completion.

Inactivity, an ended root span, HTTP stream closure and a quiet exporter **never** imply Done. Live describes the active connection and the producer's last reported lifecycle; it does not prove that a producer process is still alive. A producer that crashes without a terminal checkpoint remains non-completed. The timeline's mark is **Latest received span**, not an invented wall-clock position.

### Producer compatibility

This is additive: existing OTLP exporters remain unchanged and their traces work as recorded/followed traces. Ordinary completed-span export cannot reveal work before it is exported. To show an in-progress run, a producer must export checkpoints while working and an explicit terminal checkpoint when it finishes:

1. Keep a stable trace ID, root span ID and root start time.
2. Export root observations with their actually observed end time and `sigiro.trace.state=running`.
3. Export child spans as they become available. Update payload/token/cost attributes only from actual observations.
4. Export the final root observation with `sigiro.trace.state=completed` and its final end time.

Checkpoint durations must increase. The initial query and stream select the longest observation per span ID **before** applying the 2,000-unique-span display cap. The trace explorer also selects the latest root observation, so checkpoints do not duplicate run rows, facets or chart counts. This does not change stored telemetry into mutable records. A checkpoint with unchanged duration is not a reliable way to replace attributes.

## Stream API

`GET /v1/traces/{32-hex-trace-id}/stream`

- Uses existing API authentication, `traces:read` authorization and tenant isolation. No bearer tokens in URLs. Open-mode requests omit stale browser credentials.
- `text/event-stream`, `Cache-Control: no-store, no-transform`, `X-Accel-Buffering: no`.
- `ready` event after connection; `snapshot` events contain `{ "spans": [...], "truncated": false }`.
- The server reads stored spans once per second and emits a full snapshot only when its content changes. This is a genuine HTTP event stream, **not an ingest-event subscription**; visibility also depends on ingest flushing. There is no claimed sub-second latency.
- Heartbeat comments every ten seconds. Connections rotate after sixty seconds; the client reconnects with backoff and a fresh full snapshot. No replay cursor is needed.
- Credentials are revalidated before each read. `stream-error` distinguishes expired/invalid authorization from temporary authentication/query failures. Unsupported servers fail explicitly; they are not presented as live.
- At most 32 concurrent streams per process, in addition to existing query admission limits. Excess streams receive HTTP 429. The configured query row cap is honored; partial results set `truncated`.
- The client cancels on pause, trace change or unmount and reconnects after stream/read failures. It rejects malformed/oversized event envelopes.

The Next development proxy delegates compression to the backend so gzip does not buffer frames. Hosted proxy/runtime validation is still required before claiming a deployment is streaming correctly.

## Metadata and totals

- LLM classification: recorded model or supported `gen_ai.operation.name`; tool classification: recorded `gen_ai.tool.name` / `tool.name` or `execute_tool`. Agent operations are separate from their calls.
- Models and provider names come from recorded attributes. Unknown identities use generic semantic icons, not guessed provider logos.
- Input/output tokens: `gen_ai.usage.input_tokens` / `output_tokens`, with `prompt_tokens` / `completion_tokens` compatibility.
- USD cost: explicit `gen_ai.usage.cost_usd` or `sigiro.cost.usd` only. No pricing table, currency inference or estimated charges.
- Summary amounts sum recorded LLM/tool call metrics and exclude agent rollups to avoid double counting. Partial instrumentation yields a partial recorded sum, not a billing total. Missing values say **Not recorded**; recorded zero remains zero.

## Reproducing checks

```sh
node --test dashboard/tests/trace-waterfall.test.mjs

# Run against an isolated OPEN-mode local backend with its compiled dashboard.
# The test refuses non-loopback origins and produces measured PBKDF2/HTTP work.
UI_ORIGIN=http://127.0.0.1:20995 \
SIGIRO_TEST_OTLP_PORT=20996 \
SIGIRO_UI_EVIDENCE=/tmp/sigiro-trace-evidence \
node dashboard/tests/trace-waterfall-real-browser.mjs
```

The browser test uses an isolated named agent-browser session and closes it. It checks real streamed arrivals, explicit completion, pause/resume, retained interaction state, inspector reopening/dismissal/focus, an actual HTTP 404, light/dark layouts and mobile sheet bounds. A separate, clearly labeled synthetic OTLP rendering fixture checks LLM/tool colors, known token/cost values, collapsed activity and provider/model labels; it does not call a model or establish real provider pricing. It records screenshots, a HAR and sampled axe results. This is not full WCAG certification, hosted JWT/tenant-isolation proof or a performance benchmark.
