# Agent session logs in sigiro (proof of concept)

Coding agents already write everything they do to session logs on disk. This
tool shows those sessions in sigiro as traces, read from the logs in place,
with no exporter to configure in the agent.

Status: proof of concept for #271. Runs beside sigiro as a separate process; a
real version would be `sigiro agents watch`.

## The scenario

> "My agent felt slow this week. Why?"

1. sigiro is already running (`sigiro serve`).
2. Run `sigiro-agent-logs watch` once. It finds pi and Claude Code logs, sends
   every finished run, then keeps up as you work.
3. Ask your agent, which has `sigiro mcp`: *"Use sigiro: where did my agents'
   time go this week, and what failed?"* It runs the queries in
   [`questions.sql`](questions.sql) and answers from your own history.
4. Open the slowest run in the dashboard's trace view to see the waterfall.

On the author's machine (144 pi sessions, 635 MB of logs) step 3 found that
in the last 7 days **model calls that hung and then died with `ECONNRESET` or
`ETIMEDOUT` cost about 25 hours**, the worst one 62 minutes. The fix it points
at is a short stream idle timeout in the agent, so a dead connection is
retried in minutes instead of an hour.

## What becomes a trace

| Log | sigiro |
|---|---|
| A run: a prompt or a harness wake-up (finished background job, queued message) and the agent's work until the next one | One trace. Root span `pi · <project> · prompt` or `· wake-up` (`gen_ai.operation.name = invoke_agent`) |
| A model response | `chat <model>` span from the previous record to the response, with `gen_ai.usage.*` tokens. Failed responses have status ERROR and the harness's error line |
| A tool call and its result | `execute_tool <tool>` span, ERROR when the result is an error |
| Session id, working directory | `gen_ai.conversation.id`, `process.working_directory` |
| Where the text is | `agent.log.file` and `agent.log.offset` on every span |

Idle time between runs (waiting for you, or for a background job) is not part
of any trace, so durations measure the agent's work only.

## What stays on disk

Prompts, responses, thinking and tool arguments are never sent. sigiro stores
names, timings, token counts, ids and file offsets. The logs remain the source
of truth: read the text from `agent.log.file` at `agent.log.offset` when you
need it.

## How it works

1. `find` lists session logs changed since the last sync (all of them the
   first time).
2. DuckDB with the [quackie_stack](https://github.com/teaguesterling/duckdb_quackie_stack)
   community extension reads them in place (`read_session_events`,
   `read_session_list`).
3. [`derive.sql`](derive.sql) shapes finished runs into OTLP/JSON requests.
4. `curl` posts them to sigiro's OTLP/HTTP endpoint. Batching is
   deterministic, so a resent request is stored once.
5. Sent runs are recorded in `$XDG_STATE_HOME/sigiro-agent-logs` only after
   sigiro accepted every request.

A run is sent once it is finished: a later run exists in the session, or the
session has been idle for `SIGIRO_AGENT_LOGS_IDLE_MINUTES` (default 10).

| Measured on 144 sessions, 635 MB | |
|---|---|
| First sync | 4,988 runs, 75,651 spans in about 25 s |
| Later syncs | about 1 s (only changed logs are read) |
| Querying the logs directly on every dashboard request instead | 5 to 14 s per query, one query out of memory at 19 GB |

## Try it

Needs `duckdb` 2.x and `curl`. Install the extension once:
`duckdb -c "INSTALL quackie_stack FROM community"`.

```bash
# a throwaway sigiro on :39999 (dashboard) and :34318 (OTLP), apart from yours
tools/agent-logs/dev-server --fresh

# in another terminal
SIGIRO_OTLP_ENDPOINT=http://127.0.0.1:34318 \
SIGIRO_AGENT_LOGS_STATE=$HOME/.local/state/sigiro-agent-logs-dev-sync \
  tools/agent-logs/sigiro-agent-logs watch

# ask it
SIGIRO_ENDPOINT=http://127.0.0.1:39999 claude mcp add sigiro-agents -- sigiro mcp
```

Against your normal sigiro, drop the two overrides.

## Known gaps

- Claude Code logs go through the same path but were not tested here (none on
  the test machine). Codex and opencode are not wired in.
- quackie_stack is v0.1.0 with one maintainer; pin it before relying on it.
- A run that is still in progress is not shown until it finishes.
- `find -newermt`, `stat -c` and `touch -d` assume GNU coreutils.
