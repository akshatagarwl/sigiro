"use client";

import {
  Popover,
  PopoverClose,
  PopoverContent,
  PopoverDescription,
  PopoverTitle,
} from "@ui-sdk/react/popover";
import { CircleAlert, Sparkles, X } from "lucide-react";
import { parseAsString, useQueryState } from "nuqs";
import { useMemo, useRef, useState } from "react";

import { TraceWaterfall } from "@/components/sigiro/trace-waterfall";
import { Button } from "@/components/ui/button";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useIsMobile } from "@/hooks/use-mobile";
import type { Row } from "@/lib/sigiro/query";
import {
  costLabel,
  spanMetadata,
  tokenLabel,
  traceStatus,
  traceSummary,
} from "@/lib/sigiro/span-metadata";
import {
  durationLabel,
  parsePayload,
  type Span,
  traceModel,
} from "@/lib/sigiro/trace";
import type { TraceConnection } from "@/lib/sigiro/trace-stream";

function Payload({ value }: { value: unknown }) {
  const parsed = parsePayload(value);
  return (
    <pre className="trace-payload">
      {typeof parsed === "string" ? parsed : JSON.stringify(parsed, null, 2)}
    </pre>
  );
}

function SpanInspector({
  span,
  traceId,
  start,
  duration,
  connection,
}: {
  connection: TraceConnection;
  span: Span;
  traceId: string;
  start: number;
  duration: number;
}) {
  const metadata = spanMetadata(span);
  const state = span.error
    ? "Failed"
    : metadata.state
      ? traceStatus(span, connection)
      : "Recorded";
  const stateStyles: Record<string, string> = { Failed: "error", Live: "live" };
  const attributes = parsePayload(span.row.span_attributes);
  const entries =
    attributes && typeof attributes === "object" && !Array.isArray(attributes)
      ? Object.entries(attributes)
      : [];
  const output = (key: string) =>
    /(?:output|completion|response)/i.test(key) &&
    !/(?:tokens|model|cost)/i.test(key);
  const payloads = [
    {
      title: "Input",
      entries: entries.filter(
        ([key]) =>
          /(?:input|prompt|request|messages)/i.test(key) &&
          !/(?:tokens|model|cost)/i.test(key)
      ),
    },
    { title: "Output", entries: entries.filter(([key]) => output(key)) },
  ];
  const metrics = [
    ["Duration", durationLabel(span.duration)],
    ["Started", `+${durationLabel(span.start - start)}`],
    ["Recorded cost (USD)", costLabel(metadata.cost)],
    ["Tokens in", tokenLabel(metadata.inputTokens)],
    ["Tokens out", tokenLabel(metadata.outputTokens)],
  ];
  return (
    <>
      <div className="trace-inspector-heading">
        <div>
          <PopoverTitle>{span.name}</PopoverTitle>
          <PopoverDescription>
            {metadata.kind === "llm"
              ? "LLM call"
              : metadata.kind === "tool"
                ? "Tool call"
                : "Span"}{" "}
            · {metadata.provider ? `${metadata.provider} · ` : ""}
            {metadata.model ?? span.service}
          </PopoverDescription>
        </div>
        <span
          className="trace-state"
          data-state={stateStyles[state] ?? "stored"}
        >
          {state}
        </span>
        <PopoverClose aria-label="Close span inspector">
          <X aria-hidden="true" />
        </PopoverClose>
      </div>
      <dl className="trace-inspector-metrics">
        {metrics.map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      {span.error && (
        <div className="trace-failure" role="alert">
          <CircleAlert aria-hidden="true" />
          <p>
            {span.row.status_message
              ? String(span.row.status_message)
              : "This span reported an error without a status message."}
          </p>
        </div>
      )}
      <Tabs defaultValue="io" key={span.id}>
        <TabsList>
          <TabsTrigger value="io">Input / output</TabsTrigger>
          <TabsTrigger value="events">Events</TabsTrigger>
          <TabsTrigger value="attributes">Attributes</TabsTrigger>
        </TabsList>
        <TabsContent value="io">
          {payloads.map(({ title, entries: values }) => (
            <section key={title} className="trace-payload-section">
              <h3>{title}</h3>
              {values.length ? (
                values.map(([key, value]) => (
                  <div key={key}>
                    <p className="trace-attribute-key">{key}</p>
                    <Payload value={value} />
                  </div>
                ))
              ) : (
                <p className="trace-secondary">
                  No {title.toLowerCase()} attributes recorded.
                </p>
              )}
            </section>
          ))}
        </TabsContent>
        <TabsContent value="events">
          <Payload value={span.row.events_json} />
        </TabsContent>
        <TabsContent value="attributes">
          <h3>Span</h3>
          <Payload value={attributes} />
          <h3>Resource</h3>
          <Payload value={span.row.resource_attributes} />
          <h3>Links</h3>
          <Payload value={span.row.links_json} />
        </TabsContent>
      </Tabs>
      <div className="trace-inspector-links">
        <Button asChild variant="outline" size="sm">
          <a
            href={`/dashboard/logs/?trace_id=${traceId}&timestamp=${Math.floor(start / 1000) - 60_000}-${Math.ceil((start + duration) / 1000) + 60_000}`}
          >
            Trace logs
          </a>
        </Button>
        <Button asChild variant="outline" size="sm">
          <a
            href={`/dashboard/profiles/?service=${encodeURIComponent(span.service)}&ptype=cpu&trace=${traceId}&span=${span.id}&from=${Math.floor(span.start / 1000) - 60_000}&to=${Math.ceil((span.start + span.duration) / 1000) + 60_000}`}
          >
            Span profile
          </a>
        </Button>
        <span className="trace-span-id">{span.id}</span>
      </div>
    </>
  );
}

export function TraceWorkspace({
  rows,
  traceId,
  truncated,
  connection,
}: {
  rows: Row[];
  traceId: string;
  truncated: boolean;
  connection: TraceConnection;
}) {
  const model = useMemo(() => traceModel(rows), [rows]);
  const summary = traceSummary(model.spans);
  const [selectedId, setSelectedId] = useQueryState(
    "span",
    parseAsString.withOptions({ history: "replace", shallow: true })
  );
  const [open, setOpen] = useState(Boolean(selectedId));
  const anchor = useRef<HTMLElement | null>(null);
  const mobile = useIsMobile();
  const selected = model.byId.get(selectedId ?? "");
  const root =
    model.spans.find((span) => !model.byId.has(span.parent)) ?? model.spans[0];
  const state = traceStatus(root, connection);
  const live = state === "Live";
  const hasCalls = summary.llmCalls > 0 || summary.toolCalls > 0;
  const metrics = [
    ["Duration", durationLabel(model.duration)],
    ...(!hasCalls
      ? [
          ["Spans", model.spans.length],
          ["Services", new Set(model.spans.map((span) => span.service)).size],
        ]
      : []),
    ["Errors", summary.errors],
    ...(hasCalls
      ? [
          ["Recorded cost (USD)", costLabel(summary.cost)],
          ["Recorded tokens", tokenLabel(summary.tokens)],
          ["LLM calls", summary.llmCalls],
          ["Tool calls", summary.toolCalls],
        ]
      : []),
  ];
  const select = (span: Span, element: HTMLElement | null) => {
    anchor.current = element;
    void setSelectedId(span.id);
    setOpen(true);
  };
  return (
    <section className="trace-workspace" data-trace-workspace={rows.length}>
      <header className="trace-heading">
        <Sparkles aria-hidden="true" />
        <div className="trace-heading-copy">
          <p className="trace-eyebrow">{hasCalls ? "Agent trace" : "Distributed trace"}</p>
          <h2>{root?.name ?? traceId}</h2>
        </div>
        <span
          className="trace-state"
          data-state={state.toLowerCase()}
          title={
            live
              ? "Connected stream; producer last reported running."
              : undefined
          }
          role="status"
        >
          {state}
        </span>
      </header>
      <dl className="trace-summary" aria-label="Loaded trace summary" data-agent={hasCalls || undefined}>
        {metrics.map(([label, value]) => (
          <div
            key={label}
            data-error={(label === "Errors" && summary.errors > 0) || undefined}
          >
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      {truncated && (
        <p className="trace-warning" role="status">
          Showing the first 2,000 spans. Timeline and totals describe this
          subset, not the complete trace.
        </p>
      )}
      {selectedId && !selected && (
        <p className="trace-warning" role="status">
          The linked span is not in the loaded spans.
        </p>
      )}
      <TraceWaterfall
        rows={rows}
        selectedId={selectedId}
        onSelect={select}
        live={live}
      />
      <Popover
        open={open && Boolean(selected)}
        onOpenChange={setOpen}
        presentation={mobile ? "sheet" : "popover"}
      >
        <PopoverContent
          className="trace-inspector"
          anchor={anchor.current}
          side="bottom"
          align="end"
          collisionPadding={16}
          finalFocus={() => {
            if (anchor.current?.isConnected) return anchor.current;
            return (
              document.querySelector<HTMLElement>(
                `[data-span-row="${CSS.escape(selectedId ?? "")}"]`
              ) ??
              document.querySelector<HTMLElement>(
                "[data-slot='waterfall-row'][tabindex='0']"
              )
            );
          }}
        >
          {selected && (
            <SpanInspector
              connection={connection}
              span={selected}
              traceId={traceId}
              start={model.start}
              duration={model.duration}
            />
          )}
        </PopoverContent>
      </Popover>
    </section>
  );
}
