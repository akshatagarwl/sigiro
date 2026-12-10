"use client"

import { IconMoon, IconRefresh, IconSun } from "@tabler/icons-react"
import { useTheme } from "next-themes"
import { usePathname } from "next/navigation"

import { Button } from "@/components/ui/button"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Toggle } from "@/components/ui/toggle"
import { TimeRangePicker } from "@/components/sigiro/time-range-picker"
import { useControls, useSql } from "@/lib/sigiro/controls"
import { ts } from "@/lib/sigiro/query"

const ALL = "__all__"

/** Services seen in the window, for the header's service filter. */
function ServiceSelect() {
  const { service, setService } = useControls()
  const services = useSql(
    "service-list",
    (w) =>
      `SELECT DISTINCT service_name AS s FROM sigiro_spans WHERE timestamp >= ${ts(w.from)} AND timestamp < ${ts(w.to)} UNION SELECT DISTINCT service_name FROM sigiro_logs WHERE timestamp >= ${ts(w.from)} AND timestamp < ${ts(w.to)} ORDER BY 1`
  )
  const names = (services.data ?? []).map((row) => String(row.s ?? "")).filter(Boolean)
  if (service && !names.includes(service)) names.unshift(service)
  return (
    <Select
      value={service || ALL}
      onValueChange={(value) => setService(value === ALL ? "" : value)}
    >
      <SelectTrigger className="w-36 sm:w-44" size="sm" aria-label="Service" data-action="service">
        <SelectValue />
      </SelectTrigger>
      <SelectContent className="rounded-xl">
        <SelectItem value={ALL} className="rounded-lg">
          All services
        </SelectItem>
        {names.map((name) => (
          <SelectItem key={name} value={name} className="rounded-lg">
            {name}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

const TITLES: Record<string, string> = {
  "/": "Overview",
  "/traces/": "Traces",
  "/logs/": "Logs",
  "/profiles/": "Profiles",
  "/sql/": "SQL",
}

export function SiteHeader({ embedded = false }: { embedded?: boolean }) {
  const pathname = usePathname()
  const { start, end, from, to, setWindow, live, setLive, refresh } = useControls()
  const isSql = pathname.replace(/\/$/, "") === "/sql"
  const { resolvedTheme, setTheme } = useTheme()
  if (pathname === "/" && !embedded) return null

  return (
    <div className={embedded ? "overview-module-header" : "flex min-h-14 shrink-0 items-center gap-2 border-b"}>
      {/* Wraps on a phone: the filters drop under the title instead of pushing the page sideways. */}
      <div className="flex w-full flex-wrap items-center gap-1 px-4 py-2 lg:gap-2 lg:px-6">
        <div>
          <h1 className={embedded ? "text-lg font-medium" : "text-base font-medium"}>{TITLES[pathname] ?? "Sigiro"}</h1>
          {embedded && <p className="text-muted-foreground text-xs">Recorded spans and logs · selected time window</p>}
        </div>
        <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-2">
          {isSql ? (
            <span className="text-muted-foreground text-xs">Time is controlled by SQL</span>
          ) : (
            <>
              {pathname === "/" && <ServiceSelect />}
              <TimeRangePicker start={start} end={end} onChange={setWindow}
                displayLabel={embedded ? new Intl.DateTimeFormat("en", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false }).formatRange(from, to) : undefined} />
              <Toggle
                variant="outline"
                size="sm"
                pressed={live}
                onPressedChange={setLive}
                aria-label="Live refresh every 10 seconds"
                data-action="live"
              >
                <span
                  className={`size-2 rounded-full ${live ? "bg-success animate-pulse" : "bg-muted-foreground/40"}`}
                />
                Live
              </Toggle>
              <Button
                variant="outline"
                size="icon"
                className="size-8"
                onClick={refresh}
                aria-label="Refresh"
                data-action="refresh"
              >
                <IconRefresh />
              </Button>
            </>
          )}
          <Button
            variant="ghost"
            size="icon"
            className="size-8"
            aria-label="Toggle theme"
            onClick={() => setTheme(resolvedTheme === "dark" ? "light" : "dark")}
          >
            {resolvedTheme === "dark" ? <IconSun /> : <IconMoon />}
          </Button>
        </div>
      </div>
    </div>
  )
}
