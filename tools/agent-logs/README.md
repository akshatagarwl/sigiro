# Coding-agent session logs in sigiro

Coding agents already write everything they do to session logs on disk.
`sigiro serve` reads the pi (`~/.pi/agent/sessions`) and Claude Code
(`~/.claude/projects`) logs in place and shows each run as a trace, with no
exporter to configure in the agent and no import step. `SIGIRO_AGENT_LOGS=off`
turns it off. See #271.

## The scenario

> "My agent felt slow this week. Why?"

1. Run `sigiro serve`. Within a minute, your agent sessions are traces in the
   `default` project.
2. Ask your agent, connected to sigiro's MCP endpoint (`/mcp`): *"Use sigiro: where did my agents'
   time go this week, and what failed?"* It runs the queries in
   [`questions.sql`](questions.sql) and answers from your own history.
3. Open the slowest run in the dashboard's trace view to see the waterfall.

On the author's machine (159 pi sessions, 1 GB of logs) this found that model
calls which hung and then died with `Request timed out`, `ECONNRESET` or
`ETIMEDOUT` cost 25 to 56 hours of agent time a week (summed over sessions
that ran in parallel). The fix it points at is a short stream
idle timeout in the agent, so a dead connection is retried in minutes instead
of an hour.

## What becomes a trace

| Log | sigiro |
|---|---|
| A run: a prompt or a harness wake-up (finished background job, queued message) and the agent's work until the next one | One trace. Root span `pi · <project> · prompt` or `· wake-up` (`gen_ai.operation.name = invoke_agent`) |
| A model response | `chat <model>` span from the previous record to the response, with `gen_ai.usage.*` tokens. Failed responses have status ERROR and the first 160 characters of the harness's error line |
| A tool call and its result | `execute_tool <tool>` span, ERROR when the result is an error |
| Session id, working directory | `gen_ai.conversation.id`, `process.working_directory` |
| The prompt and the replies, redacted | `gen_ai.input.messages` on the root span, `gen_ai.output.messages` on each `chat` span |
| A tool call's input and output, redacted | `gen_ai.tool.call.arguments` and `gen_ai.tool.call.result` on its `execute_tool` span |
| Where the full record is | `agent.log.file` and `agent.log.record_id` on every span |

Idle time between runs (waiting for you, or for a background job) is not part
of any trace, so durations measure the agent's work only.

## What stays on disk

sigiro keeps names, timings, token counts, ids and harness error lines, and,
with Atuin Threads' defaults, the conversation and the tool calls. See #291.

| Text | Kept as |
|---|---|
| Your prompts, the model's replies | Redacted: a secret becomes `****` ([Atuin's patterns](../../src/secrets.rs), then [Kingfisher's rules](../../src/secrets/kingfisher.rs)) |
| A tool call's input and output | Redacted, each held to 64 KiB (its start and end) |
| A call running a command with a credential in it | The tool's name only |
| A call reading a credential file, or running `gh auth token`, `kubectl get secret` and the like | Its input, no output |
| A write to a credential file | Its file name, no content, no output |
| Text that cannot be redacted in 250 ms | `[not captured: could not be redacted in time]` |
| Reasoning, system prompts, harness messages, images | Not kept |

The redaction runs inside the reader, so unredacted text never reaches
sigiro's storage. The text stays in this server's data directory for
`SIGIRO_RETENTION_DAYS`. `SIGIRO_AGENT_LOGS_CONTENT=off` keeps metadata only
from the next sync on. The logs remain the source of truth: find the full
record in `agent.log.file` by `agent.log.record_id`.

## How it works

The code is in [`src/agent_logs.rs`](../../src/agent_logs.rs).

1. Every minute, list the session logs changed since the last sync (all of
   them the first time).
2. A DuckDB of its own (1 GB, two threads, spilling to
   `<data dir>/agent-logs/tmp`, able to read only the log directories) reads
   them with the [quackie_stack](https://github.com/teaguesterling/duckdb_quackie_stack)
   extension, compiled into sigiro, using
   [`read.sql`](../../src/agent_logs/read.sql).
3. [`derive.sql`](../../src/agent_logs/derive.sql) shapes the spans not yet
   sent into OTLP/JSON requests, which go through sigiro's normal ingest.
   Batching is deterministic, so a resent request is stored once.
4. Once sigiro has committed them, finished runs are recorded in
   `<data dir>/agent-logs/sent-runs.tsv`, and the spans sent of runs still
   going in `sent-spans.tsv`, which keeps only those.

Runs are stored live. A `chat` span goes out on the sync after its response
is written, and an `execute_tool` span on the sync after its result is, so a
running session is searchable within about a minute. These spans carry
`gen_ai.conversation.id` and `process.working_directory` themselves. The root
span covers the whole run, so it goes out once the run is finished: a later
run exists in the session, or the session has been idle for 10 minutes.

quackie_stack holds a whole log in memory at about 50 times its size, so a
log over 8 MiB is read in pieces of whole lines, written one at a time to
`<data dir>/agent-logs/pieces/` and removed after. Each piece's events get
back the log's file name, line numbers and turn numbers, so the traces are
the ones a whole read gives. A pi piece repeats the session header; a Claude
Code piece starts at a `user` record, so no response is split. A pi line too
large for a piece drops `message.details` (what pi's interface shows of a
tool call, which read.sql never reads). A log that still needs more than the
reader's memory is skipped with a warning, and not read again unless it
shrinks.

| Measured on 159 sessions, 1 GB | |
|---|---|
| First sync | 5,020 runs, 77,720 spans in about 30 s, peak RSS 1.4 GB |
| Between syncs | about 60 MB RSS; only changed logs are read again |
| Large logs | read in pieces: 36 pi logs of 8 to 181 MB (60 days), none skipped, peak RSS 484 MB with text off |

Most of the reader's memory is DuckDB's JSON functions keeping each vector's
parsed documents. Fixes are proposed upstream in
teaguesterling/duckdb_quackie_stack#2 and duckdb/duckdb#30063; sigiro uses a
fork with the quackie_stack ones until they are released.

## Checking the SQL without building sigiro

[`scripts/agent-logs-derive.sh`](../../scripts/agent-logs-derive.sh) runs
`read.sql` and `derive.sql` in the `duckdb` CLI with quackie_stack installed
(`INSTALL quackie_stack FROM community`).

## Known gaps

- Claude Code logs are tested on fixtures only. Codex and opencode are not
  wired in.
- A run that is still in progress is not shown until it finishes.
