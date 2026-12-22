---
title: CLI
description: Every sigiro subcommand, its arguments, and the environment variables it reads, including hosted signup and login.
sidebar:
  order: 2
---

`sigiro` has eight subcommands. Client commands print indented JSON on success;
server commands remain attached to their protocol or listener.

For a new hosted account, run `sigiro signup --name "Your Name" --email
you@example.com`. It emails a six-digit OTP, prompts for it securely in the
terminal, creates and activates exactly one personal workspace, completes OAuth
device authorization internally, and stores refresh/access credentials in a
[sops](https://github.com/getsops/sops) file encrypted to your age key. For an
existing account, use browser-based `sigiro auth login`; `--no-browser` prints
its verification URL instead. `sigiro auth status`, `sigiro auth token`, and
`sigiro auth logout` manage the stored session.

The login needs `sops` on `PATH` and an age key. sigiro encrypts to the first
of these that is set:

1. `SIGIRO_SOPS_AGE_RECIPIENTS` (comma-separated `age1…` keys);
2. `SOPS_AGE_RECIPIENTS`;
3. the public keys in the identity file sops decrypts with: `SOPS_AGE_KEY_FILE`,
   then `~/.config/sops/age/keys.txt`, then `sops/age/keys.txt` in the platform
   config directory.

Without a key, create one with `age-keygen -o ~/.config/sops/age/keys.txt`. The
file is `~/.config/sigiro/credentials.sops.json` (under `$XDG_CONFIG_HOME` when
set) on every platform, apart from the server's data, so clearing the data
directory keeps the login. An earlier release kept it in `~/Library/Application
Support/sigiro` on macOS; the CLI moves it on first use. Set
`SIGIRO_CREDENTIALS_FILE` to keep it elsewhere.

The global flag `--token <TOKEN>` is an explicit override for automation. It
overrides `SIGIRO_ACCESS_TOKEN`. Open-mode self-hosted servers do not require it;
servers that verify OAuth/JWT tokens do.

All client subcommands (`status`, `mcp`) pick their server in this order:

1. `SIGIRO_ENDPOINT`, when it is set;
2. `https://sigiro.com`, when `sigiro auth login` or `sigiro signup` stored a
   session;
3. `http://localhost:9999` otherwise.

So after you sign in to hosted sigiro, these commands talk to `sigiro.com` even
when a local `sigiro serve` is running. Set `SIGIRO_ENDPOINT=http://localhost:9999`
to reach the local server instead, or run `sigiro auth logout`.

## Hosted agent authentication

Sigiro uses the official Agent Auth implementation internally and does not expose
a second onboarding CLI. For delegated host registration, one-time approval,
least-privilege capability grants, token use, key rotation, and revocation, see
[Onboard an agent with Agent Auth](/docs/how-to/agent-auth).

## ingest-keys

Fixed keys for long-running services on hosted sigiro, in place of the
15-minute `sigiro auth token`. A key belongs to the workspace your login is bound
to, is sent as `Authorization: Bearer <key>`, and can only send telemetry.

| Command                                  | Does                                                    |
| ---------------------------------------- | ------------------------------------------------------- |
| `sigiro ingest-keys create --name <NAME>` | Creates a key and prints it once; only its hash is kept |
| `sigiro ingest-keys list`                | Lists ids, names, last use and revocation, no secrets   |
| `sigiro ingest-keys revoke <ID>`         | Revokes a key; its senders get `401` from then on        |

Only your own login can manage keys; an Agent Auth token or an ingest key
cannot.

## serve

Starts the OTLP gRPC server, the OTLP HTTP server, and the query API.

| Flag                      | Overrides               | Default                 |
| ------------------------- | ----------------------- | ----------------------- |
| `--data-dir <PATH>`       | `SIGIRO_DATA_DIR`       | `~/.local/share/sigiro` |
| `--http-port <PORT>`      | `SIGIRO_HTTP_PORT`      | `9999`                  |
| `--otlp-http-port <PORT>` | `SIGIRO_OTLP_HTTP_PORT` | `4318`                  |
| `--otlp-grpc-port <PORT>` | `SIGIRO_GRPC_PORT`      | `4317`                  |

Everything the server needs is built into the binary: it downloads nothing at
start and runs offline.

A server without auth (the default for a self-hosted server) also serves the
web dashboard at `http://localhost:9999/dashboard/`. The dashboard is built into
the binary. Set `SIGIRO_DASHBOARD_DIR` to the directory that holds a different
static build (`dashboard/dist`) to serve that one instead.

### Storage and ingest

A `200` (OTLP/HTTP) or `OK` (OTLP/gRPC) means the request's rows are committed
to the project's DuckLake catalog and survive a restart. A request that cannot
be committed gets `503` with `Retry-After: 1` (gRPC `UNAVAILABLE`). Nothing from
it was stored, so retrying it cannot store it twice. Only the disk cap answers
`507`.

Small commits are stored in the catalog file instead of as one Parquet file
each. Each project's writer runs DuckLake's `CHECKPOINT` every hour while it is
busy and once when it goes idle. The checkpoint writes the stored rows to
Parquet and merges small files. A failed checkpoint is retried after 30
seconds, then less often, and never stops ingest. `GET /health` lists, under
`storage`, each project's last checkpoint, its failures since the last success,
its data files and the rows still waiting for a checkpoint.

`sigiro serve` also reads the session logs of coding agents on this machine
(pi in `~/.pi/agent/sessions`, Claude Code in `~/.claude/projects`) about once
a minute, in place, and stores each run as a trace in the `default` project,
live: a `chat` span per model response and an `execute_tool` span per tool
call within about a minute, and a root span per prompt or wake-up once its run
has finished (the next prompt, or 10 minutes idle), with names, timings, token counts,
ids and harness error lines. It keeps the conversation and the tool calls the
way Atuin Threads does: the prompt (`gen_ai.input.messages` on the root span),
each reply (`gen_ai.output.messages` on its `chat` span) and each tool call's
input and output (`gen_ai.tool.call.arguments` and `gen_ai.tool.call.result`).
All of it is redacted with Atuin's credential patterns and then
[Kingfisher](https://github.com/mongodb/kingfisher)'s 524 rules, which replace a
secret with `****`. Each field is held to 64 KiB, keeping its start and end. A tool
call that runs a command with a credential in it keeps only the tool's name. A
call that reads a credential file (`.env`, `~/.aws/credentials`, an SSH key) or
runs a command that prints one (`gh auth token`, `kubectl get secret`) keeps
its input but not its output, and a write to a credential file keeps only the
file name. Text that cannot be redacted within 250 ms is not kept. Reasoning,
system prompts and harness messages are never stored. The text lives in this
server's data directory and follows `SIGIRO_RETENTION_DAYS`; sigiro sends it
nowhere, but anyone who can query this server, including a coordinator using it
as an edge, can read it. `SIGIRO_AGENT_LOGS_CONTENT=off` keeps only the
metadata, from the next sync on; it does not delete text already stored. Each
span names the log file and record to find the full record in. A log over 8 MiB
is read in pieces, so a long session is read in full; a log that still does
not fit in 1 GB of memory is skipped with a warning.
`SIGIRO_AGENT_LOGS=off` turns this off.

It also samples the machine it runs on once a minute into the `default`
project, as `service.name` `sigiro.host`: the semantic conventions' `system.*`
metrics for CPU time and utilization per logical CPU and mode, memory, swap,
each filesystem, each network interface, processes by state and the uptime,
plus the load average under the Collector's names
(`system.cpu.load_average.1m`). On macOS it adds `sigiro.launchd.job.count` for
the user's `gui/<uid>` and `user/<uid>` domains, and a log record (event name
`sigiro.launchd.job.change`) for each job that starts, stops or restarts, with
its label, pid, previous pid and last exit code, signal or reason. The readings
come from seven small DuckDB extensions compiled into the binary
([cpustat](https://github.com/akshatagarwl/duckdb-cpustat),
[loadavg](https://github.com/akshatagarwl/duckdb-loadavg),
[memstat](https://github.com/akshatagarwl/duckdb-memstat),
[fsstat](https://github.com/akshatagarwl/duckdb-fsstat),
[netif](https://github.com/akshatagarwl/duckdb-netif),
[procstat](https://github.com/akshatagarwl/duckdb-procstat) and
[launchd](https://github.com/akshatagarwl/duckdb-launchd)). On macOS, other
users' processes are counted without a `process.state`: only root may read it.
Only counters and job labels are stored, never command lines or environments.
`SIGIRO_HOST_METRICS=off` turns this off.

sigiro can also run OpenTelemetry receivers itself, such as syslog and Prometheus scrape, and on Linux file
tailing and journald. Set `SIGIRO_SOURCES` to an [OTAP dataflow engine](https://github.com/open-telemetry/otel-arrow/tree/main/rust/otap-dataflow)
configuration whose pipelines end in a `urn:sigiro:exporter:store` node
(`config: { project: default }`). sigiro refuses to start, with an error that
begins `refused (<reason>)`, unless:

1. The file is a regular file (not a symlink) that belongs to the user running
   sigiro and is not writable by group or others (`chmod 600`), in a directory
   others cannot write.
2. Every pipeline exports only to `urn:sigiro:exporter:store`, so nothing
   sigiro collects leaves the machine.
3. No extensions are configured (OpAMP included).
4. Every receiver address is loopback (`127.0.0.1`, `::1`, `localhost`) or on
   the tailnet (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`).

The engine's admin HTTP server stays off. While the sources run, sigiro also
checks the sockets the process listens on. If one that sigiro did not open
itself reaches beyond loopback and the tailnet, sigiro stops with an error.

`sigiro sources check <file>` runs the same checks without starting anything,
including the engine's validation of every node's options (an unknown node
type, a misspelled receiver option). It prints the pipelines it would run, or
exits non-zero with the reason. The NixOS and home-manager modules' `sources`
option runs it when the system is built.

These settings are environment variables only, read once at start:

| Variable                            | Default                    | Meaning                                                                     |
| ----------------------------------- | -------------------------- | --------------------------------------------------------------------------- |
| `SIGIRO_RETENTION_DAYS`             | `7`                        | Days of telemetry kept. `0` keeps everything                                |
| `SIGIRO_MAX_DISK_BYTES`             | `0` (off)                  | Bytes under the data directory above which ingest gets `507`                |
| `SIGIRO_CHECKPOINT_INTERVAL_SECS`   | `3600`                     | Seconds between checkpoints of a busy project                               |
| `SIGIRO_INGEST_QUEUE_BYTES`         | `134217728` (128 MiB)      | Decoded bytes waiting for a commit, all projects. Past it, requests get 503 |
| `SIGIRO_INGEST_PROJECT_QUEUE_BYTES` | `33554432` (32 MiB)        | The share of that one project may hold                                      |
| `SIGIRO_DUCKDB_MEMORY_LIMIT`        | `400MB`                    | DuckDB memory for one open project's queries                                |
| `SIGIRO_DUCKDB_INGEST_MEMORY_LIMIT` | `256MB`                    | DuckDB memory for one open project's ingest, kept apart from its queries    |
| `SIGIRO_DUCKDB_TOTAL_MEMORY_LIMIT`  | half the machine's memory  | DuckDB memory for all open projects; sets how many stay open at once        |
| `SIGIRO_DUCKDB_THREADS`             | number of CPUs             | DuckDB threads for one project's queries. Ingest uses at most 2             |
| `SIGIRO_MAX_INGEST_BODY_BYTES`      | `8388608` (8 MiB)          | Largest request body, after decompression                                   |
| `SIGIRO_SHUTDOWN_TIMEOUT_SECS`      | `5`                        | One deadline for all writers to stop at shutdown                            |
| `SIGIRO_AGENT_LOGS`                 | `on`                       | Read coding-agent session logs into traces. `off` turns it off              |
| `SIGIRO_AGENT_LOGS_CONTENT`         | `on`                       | Keep their prompts, replies and tool calls, redacted. `off` keeps metadata  |
| `SIGIRO_HOST_METRICS`               | `on`                       | Sample this machine's metrics and launchd jobs. `off` turns it off          |
| `SIGIRO_SOURCES`                    | unset                      | Engine configuration whose receivers to run                                 |

The data directory records a storage format version. Before 1.0, sigiro does
not migrate stored telemetry: a release with a new format refuses to start on
an older directory and says which one. To back up, copy the whole data
directory while sigiro is stopped. To reset, stop sigiro, move the directory
aside, and start sigiro again.

## query

`sigiro query "<SQL>"` is a **federated coordinator**, not a local client. It
resolves one or more edges, pushes a partial query to each edge, and folds the
partials into one answer.

| Flag                      | Type       | Default |
| ------------------------- | ---------- | ------- |
| `<SQL>`                   | string     | none    |
| `--edge <NAME=HOST:PORT>` | repeatable | none    |
| `--full-scan`             | flag       | off     |

The edges are `SIGIRO_EDGES` (comma-separated `name=host:port`) plus every
`--edge`, used verbatim. There is no discovery. With zero edges, the command
fails rather than runs against nothing.

Therefore `sigiro query` does **not** work against hosted `sigiro.com` or
against a plain local server. An edge
must serve its data with `SIGIRO_QUERY_SURFACE=quack`, and you must name it with
`--edge` or `SIGIRO_EDGES`. To run SQL against hosted sigiro or one local server,
use the `run_query` tool of the [MCP endpoint](#mcp), or post the SQL to `/v1/query`:

```bash
curl -s https://sigiro.com/v1/query \
  -H "Authorization: Bearer $(sigiro auth token)" \
  --data "SELECT service_name, count(*) AS spans FROM sigiro_spans
          WHERE timestamp > now() - INTERVAL '1 hour' GROUP BY 1"
```

`--full-scan` allows a query with no `WHERE` bound on `timestamp`. sigiro refuses
such a query by default.

## search

`sigiro search <TERM>...` searches what coding agents did in past sessions
on the server chosen as above: the prompts, replies, and each tool call's input
and output that sigiro keeps of pi and Claude Code sessions (see
[`SIGIRO_AGENT_LOGS_CONTENT`](#serve)). It sees the text as stored, so redacted.

| Flag        | Type       | Default        |
| ----------- | ---------- | -------------- |
| `<TERM>`    | repeatable | none           |
| `--hours`   | integer    | `168` (a week) |
| `--limit`   | integer    | `20`           |

A field matches when it holds any term, case-insensitively; a term that starts
and ends with a letter, digit or `_` must match a whole word, so `OOM` does not
match `zoom`. Hits rank by the terms they match, each weighted by how rare it is
among the matching fields, then by recency. Pass the words you expect the text
to hold, and add identifiers, error codes and file names:

```bash
sigiro search "memory limit" "code: 241" MEMORY_LIMIT_EXCEEDED clickhouse
```

Each hit names its `field` (`prompt`, `reply`, `tool_input` or `tool_output`),
the `matched` terms, up to three `snippets` of text around them, the span, and
the run's `session_id` and `cwd`. The search is one read-only query sent to
`/v1/query`, so it needs no index and no access beyond reading telemetry. The
MCP tool `search_agent_logs` runs the same search.

## status

`sigiro status` reads the `/health` endpoint of the server chosen as above and
prints the health block, plus a `recent_ingest` block with span and log counts
for the last five minutes. The `endpoint` field names the server it probed.
`/health` needs no key.

## healthcheck

`sigiro healthcheck` probes the local `/health` endpoint and exits `0` only when
the server is ready. This is the container `HEALTHCHECK`, because the distroless
image has no shell and no `curl`.

## mcp

`sigiro mcp`, the stdio adapter, was removed: it now only prints where to
connect. `sigiro serve` answers the Model Context Protocol itself, over
streamable HTTP at `/mcp` on its HTTP port. It exposes `list_services`,
`describe_service`, `run_query` and [`search_agent_logs`](#search), plus the
documentation tools (`search_docs`, `get_page`, `list_pages`,
`get_navigation`), so an analysis agent can inspect sigiro without constructing
HTTP requests itself. The tools run in the server that answers them, so they
always match the version you run, and no process is started per agent session.

Register it with your agent as an HTTP server:

```bash
claude mcp add --transport http sigiro http://localhost:9999/mcp   # Claude Code
codex mcp add sigiro --url http://localhost:9999/mcp                # Codex
pi mcp add sigiro --url http://localhost:9999/mcp                   # Pi
```

Use the port of your server if you changed `SIGIRO_HTTP_PORT`. A server
without authentication accepts MCP requests only with a loopback `Host`
(`localhost`, `127.0.0.1` or `::1`), so a web page cannot reach it through DNS
rebinding. With authentication, each tool needs its own OAuth scope:
`services:read` for `list_services` and `describe_service`, `query:read` for
`run_query` and `search_agent_logs`. Requests are stateless JSON, so a client
keeps working across a server restart.

In `run_query`, bound `timestamp` with timestamp values such as
`timestamp > now() - INTERVAL '1 hour'`; result rows render timestamps and
`duration` as microseconds since the Unix epoch, but comparing `timestamp` with
an integer fails.

The documentation tools answer from the copy of these docs built into the
binary, so they describe the release you run. The latest docs are at
`https://sigiro.com/mcp/docs`, without sign-in.

Hosted sigiro serves MCP at `https://sigiro.com/mcp`, for agents that sign in
with OAuth in a browser.
