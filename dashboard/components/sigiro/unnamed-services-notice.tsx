"use client";

import { IconAlertTriangle } from "@tabler/icons-react";

import { useSql } from "@/lib/sigiro/controls";
import { ts } from "@/lib/sigiro/query";

/** Names sigiro stores when an application sets no `service.name`. */
const UNNAMED_SERVICE_SQL =
  "service_name = 'unknown_service' OR starts_with(service_name, 'unknown_service:')";

/**
 * One line under the header when telemetry in the window arrived without a
 * `service.name`. sigiro keeps it as `unknown_service` (or the SDK's
 * `unknown_service:<process>`) rather than dropping it, so this is where the
 * reader learns the sending application needs `OTEL_SERVICE_NAME`.
 */
export function UnnamedServicesNotice() {
  const unnamed = useSql("unnamed-services", (w) => {
    const window = `timestamp >= ${ts(w.from)} AND timestamp < ${ts(w.to)}`;
    const names = [
      "sigiro_spans",
      "sigiro_logs",
      "sigiro_metrics_gauge",
      "sigiro_metrics_sum",
    ]
      .map(
        (table) =>
          `SELECT DISTINCT service_name FROM ${table} WHERE ${window} AND (${UNNAMED_SERVICE_SQL})`
      )
      .join(" UNION ");
    return `SELECT service_name AS s FROM (${names}) ORDER BY 1 LIMIT 10`;
  });
  const names = (unnamed.data ?? [])
    .map((row) => String(row.s ?? ""))
    .filter(Boolean);
  if (names.length === 0) return null;
  return (
    <div
      role="status"
      data-notice="unnamed-services"
      className="border-warning/40 bg-warning/10 flex flex-wrap items-center gap-2 border-b px-4 py-2 text-sm lg:px-6"
    >
      <IconAlertTriangle className="text-warning size-4 shrink-0" aria-hidden />
      <span className="min-w-0 flex-1">
        Some telemetry has no service name and is shown as{" "}
        {names.map((name, i) => (
          <span key={name}>
            {i > 0 ? ", " : ""}
            <code>{name}</code>
          </span>
        ))}
        . Set <code>OTEL_SERVICE_NAME</code> on the sending application.
      </span>
    </div>
  );
}
