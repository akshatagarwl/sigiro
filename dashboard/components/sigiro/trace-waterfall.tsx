"use client";

import { useVirtualizer } from "@tanstack/react-virtual";
import {
  Waterfall,
  WaterfallAxis,
  WaterfallBar,
  WaterfallColumnHeader,
  WaterfallHeaderRow,
  WaterfallIndicator,
  WaterfallMark,
  WaterfallRow,
  WaterfallRowHeader,
  WaterfallTick,
  visibleWaterfallRows,
  type WaterfallData,
  type WaterfallDataItem,
} from "@ui-sdk/react/waterfall";
import {
  Bot,
  BrainCircuit,
  ChevronRight,
  CircleAlert,
  Wrench,
  Workflow,
} from "lucide-react";
import { useMemo, useRef, useState } from "react";

import { MAX_ZOOM, useWheelZoom } from "@/components/laminar/use-wheel-zoom";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { Row } from "@/lib/sigiro/query";
import { costLabel, spanMetadata } from "@/lib/sigiro/span-metadata";
import { durationLabel, type Span, traceModel } from "@/lib/sigiro/trace";

function isIndicator(target: EventTarget | null) {
  return (
    target instanceof Element &&
    target.closest("[data-slot='waterfall-indicator']") !== null
  );
}

export function TraceWaterfall({
  rows,
  selectedId,
  onSelect,
  live,
}: {
  live: boolean;
  rows: Row[];
  selectedId: string | null;
  onSelect: (span: Span, anchor: HTMLElement | null) => void;
}) {
  const model = useMemo(() => traceModel(rows), [rows]);
  const [collapsed, setCollapsed] = useState<string[]>([]);
  const [search, setSearch] = useState("");
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [zoom, setZoom] = useState(1);
  const scroller = useRef<HTMLDivElement>(null);
  useWheelZoom(scroller, zoom, setZoom);
  const filtering = Boolean(search.trim() || errorsOnly);
  const items = useMemo(() => {
    const roots: WaterfallData = [];
    const parents = new Map<string, WaterfallDataItem>();
    const needle = search.trim().toLowerCase();
    for (const { span } of model.ordered) {
      const item: WaterfallDataItem = {
        value: span.id,
        label: `${span.name} ${span.service}`,
        start: (span.start - model.start) / 1000,
        duration: span.duration / 1000,
      };
      if (filtering) {
        if (
          (!errorsOnly || span.error) &&
          (!needle ||
            `${span.name} ${span.service} ${span.id}`
              .toLowerCase()
              .includes(needle))
        )
          roots.push(item);
      } else {
        const parent = parents.get(span.parent);
        if (parent) (parent.children ??= []).push(item);
        else roots.push(item);
      }
      parents.set(span.id, item);
    }
    return roots;
  }, [model, search, errorsOnly, filtering]);
  const expanded = model.ordered
    .filter(({ span, children }) => children && !collapsed.includes(span.id))
    .map(({ span }) => span.id);
  const visible = visibleWaterfallRows(items, expanded);
  const virtualizer = useVirtualizer({
    count: visible.length,
    getScrollElement: () => scroller.current,
    estimateSize: () => 52,
    overscan: 8,
    paddingStart: 48,
  });
  const childSpans = new Map<string, Span[]>();
  for (const span of model.spans) {
    const siblings = childSpans.get(span.parent) ?? [];
    siblings.push(span);
    childSpans.set(span.parent, siblings);
  }
  const longest = model.spans
    .filter((span) => !childSpans.has(span.id))
    .reduce<Span | undefined>(
      (slowest, span) =>
        !slowest || span.duration > slowest.duration ? span : slowest,
      undefined
    );
  const choose = (id: string | null) => {
    const span = model.byId.get(id ?? "");
    if (span)
      onSelect(
        span,
        scroller.current?.querySelector<HTMLElement>(
          `[data-span-row="${span.id}"]`
        ) ?? null
      );
  };
  return (
    <>
      <div className="trace-controls">
        <Input
          aria-label="Find spans"
          placeholder="Find spans by name, service or ID…"
          value={search}
          onValueChange={setSearch}
        />
        <Button
          variant={errorsOnly ? "secondary" : "outline"}
          aria-pressed={errorsOnly}
          onClick={() => setErrorsOnly(!errorsOnly)}
        >
          Errors only
        </Button>
        <div className="trace-zoom" role="group" aria-label="Timeline zoom">
          <Button
            variant="ghost"
            aria-label="Zoom out"
            disabled={zoom <= 1}
            onClick={() => setZoom(Math.max(1, zoom - 0.5))}
          >
            −
          </Button>
          <Button
            variant="ghost"
            aria-label={`${zoom.toFixed(1)}× Reset zoom`}
            onClick={() => {
              setZoom(1);
              if (scroller.current) scroller.current.scrollLeft = 0;
            }}
          >
            <span>{zoom.toFixed(1)}×</span>
          </Button>
          <Button
            variant="ghost"
            aria-label="Zoom in"
            disabled={zoom >= MAX_ZOOM}
            onClick={() => setZoom(Math.min(MAX_ZOOM, zoom + 0.5))}
          >
            +
          </Button>
        </div>
      </div>
      <div ref={scroller} className="trace-scroll">
        <Waterfall
          aria-label="Trace spans"
          getBarLabel={(item) => {
            const span = model.byId.get(item.value)!;
            const cost = spanMetadata(span).cost;
            return `${durationLabel(span.duration)}${cost !== undefined ? ` · ${costLabel(cost)}` : ""}${item.value === longest?.id ? " Slowest" : ""}. Starts at ${durationLabel(span.start - model.start)}`;
          }}
          items={items}
          value={selectedId}
          onValueChange={choose}
          expanded={expanded}
          onExpandedChange={(next) =>
            setCollapsed(
              model.ordered
                .filter(
                  ({ children, span }) => children && !next.includes(span.id)
                )
                .map(({ span }) => span.id)
            )
          }
          onHighlight={(_value, { index }) =>
            virtualizer.scrollToIndex(index, { align: "auto" })
          }
          range={[0, (model.duration / 1000) * 1.25]}
          aria-rowcount={visible.length + 1}
          format={(milliseconds) => durationLabel(milliseconds * 1000)}
          style={{
            height: Math.max(virtualizer.getTotalSize(), 160),
            width: `${zoom * 100}%`,
          }}
        >
          <WaterfallHeaderRow>
            <WaterfallColumnHeader>
              Span <span className="trace-secondary">· service / model</span>
            </WaterfallColumnHeader>
            <WaterfallColumnHeader aria-label="Timeline">
              <span className="sr-only">Timeline</span>
              <WaterfallAxis maxTicks={5}>
                {({ ticks }) => (
                  <>
                    {ticks.map((tick) => (
                      <WaterfallTick key={tick.time} time={tick.time}>
                        {tick.label}
                      </WaterfallTick>
                    ))}
                    {live && (
                      <WaterfallMark time={model.duration / 1000}>
                        Latest received span
                      </WaterfallMark>
                    )}
                  </>
                )}
              </WaterfallAxis>
            </WaterfallColumnHeader>
          </WaterfallHeaderRow>
          {virtualizer.getVirtualItems().map((entry) => {
            const { item } = visible[entry.index];
            const span = model.byId.get(item.value)!;
            const metadata = spanMetadata(span);
            const Icon =
              metadata.kind === "llm"
                ? BrainCircuit
                : metadata.kind === "tool"
                  ? Wrench
                  : metadata.kind === "agent"
                    ? Bot
                    : Workflow;
            const children = childSpans.get(span.id) ?? [];
            return (
              <WaterfallRow
                key={span.id}
                value={span.id}
                onClick={(event) => {
                  if (!isIndicator(event.target) && selectedId === span.id)
                    choose(span.id);
                }}
                onKeyDown={(event) => {
                  if (
                    !isIndicator(event.target) &&
                    selectedId === span.id &&
                    (event.key === "Enter" || event.key === " ")
                  )
                    choose(span.id);
                }}
                data-span-row={span.id}
                data-kind={metadata.kind}
                data-error={span.error || undefined}
                aria-rowindex={entry.index + 2}
                style={{ top: entry.start }}
              >
                <WaterfallRowHeader
                  title={`${span.name} · ${metadata.model ?? span.service}`}
                >
                  {item.children?.length ? (
                    <WaterfallIndicator aria-label={`Toggle ${span.name}`}>
                      <ChevronRight aria-hidden="true" />
                    </WaterfallIndicator>
                  ) : (
                    <span className="trace-indent" />
                  )}
                  <span className="trace-span-icon">
                    <Icon aria-hidden="true" />
                  </span>
                  <span className="trace-span-name">{span.name}</span>
                  <span className="trace-secondary trace-span-model">
                    {metadata.model ?? span.service}
                  </span>
                  {span.error && (
                    <CircleAlert
                      className="trace-error-icon"
                      aria-label="Error"
                    />
                  )}
                  {!filtering &&
                    children.length > 0 &&
                    collapsed.includes(span.id) && (
                      <span className="trace-child-count">
                        +{children.length}
                      </span>
                    )}
                </WaterfallRowHeader>
                <WaterfallBar>
                  <span className="trace-bar-fill">
                    {collapsed.includes(span.id) &&
                      children.map((child) => (
                        <span
                          key={child.id}
                          className="trace-group-activity"
                          data-kind={spanMetadata(child).kind}
                          data-error={child.error || undefined}
                          style={{
                            left: `${Math.max(0, (child.start - span.start) / Math.max(1, span.duration)) * 100}%`,
                            width: `${Math.min(100, (child.duration / Math.max(1, span.duration)) * 100)}%`,
                          }}
                        />
                      ))}
                  </span>
                  <span className="trace-bar-label">
                    {durationLabel(span.duration)}
                    {metadata.cost !== undefined && (
                      <span className="trace-bar-cost"> · {costLabel(metadata.cost)}</span>
                    )}{" "}
                    {longest?.id === span.id && (
                      <span className="trace-slowest">Slowest</span>
                    )}
                  </span>
                </WaterfallBar>
              </WaterfallRow>
            );
          })}
        </Waterfall>
      </div>
      <p
        className="trace-results"
        role="status"
        aria-live="polite"
        aria-atomic="true"
      >
        {visible.length} matching spans · Arrow keys to navigate · Enter to
        inspect · Ctrl/⌘ + scroll to zoom
      </p>
    </>
  );
}
