---
name: debug-with-sigiro
description: Debug a running service or coding agent from its OpenTelemetry data in sigiro, with bounded SQL over spans, logs, metrics and profiles. Use when a service or agent is slow, erroring, or behaving differently and its telemetry goes to sigiro; when asked for a root cause, an incident timeline, or where an agent session spent time and tokens; when a sigiro server, `SIGIRO_ENDPOINT`, its `/mcp` endpoint, or `sigiro auth token` is mentioned; or when a sigiro query comes back empty and you must tell a broken setup from missing telemetry.
---

# Debug with sigiro

sigiro stores OpenTelemetry spans, logs, metrics and profiles as Parquet and
answers SQL over them. You investigate by asking bounded SQL questions and
reporting the rows that prove the answer, not by browsing a dashboard.

Reference pages, read when you need more than this skill says:

- Columns, types and units: <https://sigiro.com/docs/reference/telemetry-tables>
- HTTP API: `GET $SIGIRO_ENDPOINT/openapi.json`
- An agent's own telemetry (Claude Code, Codex, Pi):
  <https://sigiro.com/docs/how-to/agent-telemetry> and
  <https://sigiro.com/docs/how-to/debug-agent-performance>

## 0. Find the server before anything else

```bash
sigiro status
```

It prints the endpoint it probed, its health, and how many spans and logs
arrived in the last five minutes. The client picks the server in this order:

1. `SIGIRO_ENDPOINT`, when set. The NixOS and home-manager modules set it to
   the service they run, whatever its port.
2. `https://sigiro.com`, after `sigiro auth login` or `sigiro signup`.
3. `http://localhost:9999` otherwise.

`"status": "unreachable"` is a setup problem, not an incident: go to
[When the answer is empty](#when-the-answer-is-empty). A signed-in user whose
`sigiro status` names sigiro.com while a local server runs needs
`SIGIRO_ENDPOINT` pointed at the local one.

For curl below, set the same endpoint and, for hosted sigiro only, a token:

```bash
SIGIRO_ENDPOINT="${SIGIRO_ENDPOINT:-http://localhost:9999}"
AUTH=()   # self-hosted open mode ignores authentication
# hosted: AUTH=(-H "Authorization: Bearer $(sigiro auth token)")
```

## Two interfaces, one loop

Prefer the MCP tools when the agent has them. The server serves them over
streamable HTTP at `/mcp`; register that URL once
(`pi mcp add sigiro --url http://localhost:9999/mcp`,
`claude mcp add --transport http sigiro http://localhost:9999/mcp`,
`codex mcp add sigiro --url http://localhost:9999/mcp`, or
`https://sigiro.com/mcp` for hosted sigiro, which signs in with OAuth).

| Step | MCP tool | HTTP |
|---|---|---|
| Which services exist, and since when | `list_services` | `GET /v1/services` |
| What one service sends: attribute keys, their types and how often they appear, metric kinds and how to total each | `describe_service` | `GET /v1/services/{name}` |
| Ask a question | `run_query` | `POST /v1/query`, SQL as the `text/plain` body |
| One whole trace | `run_query` on `trace_id` | `GET /v1/traces/{trace_id}` |

`sigiro query` is **not** the CLI form of `/v1/query`. It is a federated
coordinator over named edges and fails against a plain server. Do not use it to
read one server.

## 1. Discover services; never guess a name

```bash
curl -fsS "${AUTH[@]}" "$SIGIRO_ENDPOINT/v1/services"
```

Copy names verbatim. A service name is whatever `OTEL_SERVICE_NAME` (or
`service.name`) was set to, which is often not the repository, container, or
process name. A query for a name that does not exist returns zero rows, which
looks exactly like a healthy service.

Read each entry's signal counts too. A service with spans and no logs cannot
show you a log line; that is its instrumentation, not evidence.

Then describe the one you care about before writing SQL for it:
`describe_service` (`GET /v1/services/{name}`). It lists the attribute keys the
producer really sends, how often and with which types, and each metric's kind,
temporality and how to total it. Each key also carries what the OpenTelemetry
semantic conventions say about it (`otel_semconv`): standard, deprecated with its
`renamed_to`, or absent for a key custom to that producer.

Producers on older conventions send old names (`http.status_code`, not
`http.response.status_code`). Read an attribute with
`otel_semconv_attr(span_attributes, 'http.response.status_code')`: it takes the current
name, else an older name whose rename kept the meaning and type. A rename with a
`caveat` (a unit or meaning change, such as `http.server.duration` in
milliseconds becoming `http.server.request.duration` in seconds) is never
merged; convert it yourself. The whole registry is the table `otel_semconv`.

## 2. Ask bounded questions

```bash
curl -fsS "${AUTH[@]}" "$SIGIRO_ENDPOINT/v1/query" -H 'content-type: text/plain' \
  --data "SELECT span_name, count(*) AS calls,
                 quantile_cont(duration, 0.95) / 1000 AS p95_ms,
                 count(*) FILTER (WHERE status_code = 2) AS errors
          FROM sigiro_spans
          WHERE service_name = 'checkout'
            AND timestamp >= TIMESTAMP '2026-09-10 12:00:00'
            AND timestamp <  TIMESTAMP '2026-09-10 13:00:00'
          GROUP BY span_name ORDER BY p95_ms DESC LIMIT 20"
```

Rules the schema does not tell you:

- **Bound `timestamp` in every query.** Literal bounds such as
  `TIMESTAMP '2026-09-10 12:00:00'` (read as UTC) let sigiro skip Parquet
  files; `now() - INTERVAL 1 HOUR` works but reads more as history grows.
  Never compare `timestamp` with a bare integer: it is a `TIMESTAMPTZ`.
- **Units.** Results render timestamps as microseconds since the Unix epoch.
  `duration` and intervals are **microseconds**. `time_unix_nano` inside
  `events_json` stays nanoseconds.
- **Attributes are JSON text.** Read a key with
  `json_extract_string(span_attributes, 'http.route')`. Keys depend on the
  sender: find them in a sample row before filtering on one.
- **Status codes** are the OTLP enum: `0` unset, `1` ok, `2` error.
- **Tables:** `sigiro_spans`, `sigiro_logs`, `sigiro_metrics_gauge`,
  `sigiro_metrics_sum`, `sigiro_metrics_histogram`,
  `sigiro_metrics_exp_histogram`, `sigiro_profiles`. `DESCRIBE <table>` lists
  the current columns. Only `SELECT`, `WITH`, `DESCRIBE` and `SUMMARIZE` run.

A useful order for an incident: error and latency by operation (above), then
the window where it changed (bucket by `time_bucket(INTERVAL 1 MINUTE,
timestamp)`), then one slow or failing `trace_id` from that window, then the
logs that share it:

```sql
SELECT timestamp, severity_text, body
FROM sigiro_logs
WHERE trace_id = '<trace_id>'
  AND timestamp >= TIMESTAMP '2026-09-10 12:00:00'
  AND timestamp <  TIMESTAMP '2026-09-10 13:00:00'
ORDER BY timestamp
```

Compare against a baseline window of the same length before calling something
a regression. One bad hour means nothing without the hour before it.

## 3. Report

Name the finding, then the query and the rows that prove it, then the change
you believe caused it. A conclusion without its rows is a guess. Keep the SQL so
the reader can re-run it.

## When the answer is empty

An empty result has three causes, and each needs a different fix. Work down
the list in order, and do not widen the window until you have ruled out the
first two.

**1. The setup is broken.** `sigiro status` says `unreachable`, or every call
returns 401.

- Self-hosted: is `sigiro serve` running, and on which port? A module-managed
  service exports `SIGIRO_ENDPOINT` to login shells; open a new shell after
  switching. The first start downloads query extensions for 30 to 90 seconds
  and blocks until it finishes.
- Hosted: a 401 means a missing or expired token; `sigiro auth status` shows
  the login. A self-hosted server ignores authentication completely, so
  silence there is never a key problem.

**2. No telemetry arrived.** `/v1/services` is empty or lacks the service. This
is silent by design: an SDK that cannot reach its endpoint logs the failure in
the application's own process, not in sigiro. Check, in order:

- **Endpoint and port.** A self-hosted receiver listens on `4318` (OTLP/HTTP)
  and `4317` (gRPC) unless configured otherwise. Hosted sigiro takes
  `https://sigiro.com` with **no port**. A wrong port gives exactly this
  silence.
- **The application's startup log.** A bad exporter configuration reports
  itself there, at boot, and nowhere else.
- **Real traffic.** Auto-instrumentation emits per request, not at startup.
  Send a request, then check `/v1/services` again.
- **Logs specifically.** Log bridges cover named loggers (pino, winston,
  bunyan, Python `logging`). `console.log` and `print` produce no OTLP logs.

**3. Nothing is wrong in that window.** Conclude this only after
`/v1/services` lists the service with the signal you queried. Then widen the
window with new literal bounds and compare against a baseline.

## Pitfalls

- Guessing a service name instead of reading `/v1/services`.
- Filtering on one attribute name when the producer may send an older one: use
  `otel_semconv_attr`, and read `describe_service` to see which names arrive.
- An unbounded or `now()`-only query on a large history: slow, and on some
  servers refused.
- Treating microseconds as milliseconds, or comparing `timestamp` with an
  integer.
- Reading a single trace before the aggregate: one trace shows what happened
  once, not what changed.
- Treating an empty tenant as an empty incident.
