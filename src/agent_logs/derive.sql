-- Derive OTLP trace requests from coding-agent session logs, read in place.
--
-- Input: tables `ev` and `sess` from read.sql, table `done` (session_id,
-- run) for runs sent whole, and table `sent_spans` (session_id, run,
-- span_id) for spans of unfinished runs already sent. Variables:
-- idle_minutes, spans_per_request, oldest (runs that ended earlier are
-- skipped: retention would delete them). Leaves table `requests` (req, body:
-- one OTLP/JSON ExportTraceServiceRequest each), `request_runs` (req,
-- session_id, run) for the finished runs each completes, and `request_spans`
-- (req, session_id, run, span_id) for the spans each sends of unfinished runs.
--
-- Live: a span is sent once, as soon as it can no longer change, because a
-- resent span is stored again. A `chat` span is final once its record is
-- written and an `execute_tool` span once its result is, so both go out on
-- the next sync, while the run is still going. The root span grows with its
-- run, so it goes out when the run is finished.
--
-- Shape: one trace per run. A run starts when something wakes the agent (the
-- user's prompt, or the harness: a finished background job, a queued message)
-- and lasts until the agent's last record before the next wake-up, so time
-- spent idle waiting for the user or a background job is not counted. Under
-- the run's root span sit one `chat` span per model response and one
-- `execute_tool` span per tool call, named after the OpenTelemetry GenAI
-- semantic conventions. The text read.sql kept, already redacted, goes on
-- them as the conventions name it: the prompt as the root's
-- gen_ai.input.messages, a reply as its chat span's gen_ai.output.messages,
-- a tool call's input and output as gen_ai.tool.call.arguments and
-- gen_ai.tool.call.result (its output only when its verdict is `keep`).
-- Spans also carry the log file and record id to find the full record by.

-- A session can appear in more than one file (a copied or forked log holds
-- the same records). Read each session from its largest file only.
DELETE FROM ev WHERE (session_id, filename) NOT IN (
    SELECT (session_id, arg_max(filename, n)) FROM (
        SELECT session_id, filename, count(*) AS n FROM ev GROUP BY ALL
    ) GROUP BY session_id
);

-- One row per conversation record (an assistant message holds several
-- events). System records (prompt reloads on resume) are not agent work.
CREATE OR REPLACE TEMP TABLE rec AS
WITH r AS (
    SELECT
        session_id, runtime, filename, source_seq,
        any_value(record_id) AS record_id,
        min(ts)::TIMESTAMPTZ AS ts,
        any_value(turn) AS turn,
        -- A model response is the agent's, and so is a failed one, which
        -- the log may hold as a bare harness error with no content.
        CASE WHEN bool_or(actor = 'agent' OR kind = 'error') THEN 'agent'
             ELSE any_value(actor) END AS actor,
        coalesce(bool_or(ev.trigger IN ('turn', 'run')), false) AS wakes,
        any_value(ev.trigger) FILTER (WHERE ev.trigger IS NOT NULL) AS wake_trigger,
        bool_or(kind = 'error') AS has_error,
        any_value(error_text) FILTER (WHERE error_text IS NOT NULL) AS error_text,
        any_value(model) FILTER (WHERE model IS NOT NULL) AS model,
        sum(tokens_input) AS tokens_input,
        sum(tokens_output) AS tokens_output,
        sum(tokens_cache_read) AS tokens_cache_read,
        sum(tokens_cache_write) AS tokens_cache_write,
        count(*) FILTER (WHERE kind = 'tool_call') AS tool_calls,
        string_agg(text, chr(10)) FILTER (WHERE kind = 'message' AND actor = 'user') AS user_text,
        string_agg(text, chr(10)) FILTER (WHERE kind = 'message' AND actor = 'agent') AS agent_text
    FROM ev
    WHERE turn IS NOT NULL AND actor <> 'system'
    GROUP BY ALL
)
SELECT * REPLACE (
           -- A failed model call can be a bare harness error with no model:
           -- it was a call to the model the session used last.
           CASE WHEN actor = 'agent'
                THEN coalesce(model, last_value(model IGNORE NULLS) OVER (PARTITION BY session_id ORDER BY source_seq))
           END AS model),
       sum(wakes::INT) OVER (PARTITION BY session_id ORDER BY source_seq) AS run,
       lag(ts) OVER (PARTITION BY session_id ORDER BY source_seq) AS prev_ts
FROM r;

-- Every unsent run; it is finished once a later run exists or its session
-- has been idle.
CREATE OR REPLACE TEMP TABLE runs AS
SELECT *, (run < last_run
           OR session_end < now() - to_minutes(getvariable('idle_minutes'))) AS finished
FROM (
WITH t AS (
    SELECT session_id, runtime, filename, run,
           min(turn) AS turn,
           any_value(wake_trigger) FILTER (WHERE wakes) AS wake_trigger,
           min(ts) AS t0, max(ts) AS t1,
           arg_min(record_id, source_seq) AS record_id,
           any_value(model) FILTER (WHERE model IS NOT NULL) AS model,
           coalesce(sum(tokens_input), 0) AS ti, coalesce(sum(tokens_output), 0) AS tout,
           coalesce(sum(tokens_cache_read), 0) AS tcr, coalesce(sum(tokens_cache_write), 0) AS tcw,
           count(*) FILTER (WHERE actor = 'agent') AS model_calls,
           sum(tool_calls) AS tool_calls,
           bool_or(has_error) AS has_error,
           any_value(error_text) FILTER (WHERE error_text IS NOT NULL) AS error_text,
           any_value(user_text) FILTER (WHERE wakes AND user_text IS NOT NULL) AS prompt
    FROM rec WHERE run > 0 GROUP BY ALL
)
SELECT t.*,
       md5(t.session_id || ':' || t.run) AS trace_id,
       left(md5(t.session_id || ':' || t.run || ':root'), 16) AS root_id,
       max(t.run) OVER (PARTITION BY t.session_id) AS last_run,
       max(t.t1) OVER (PARTITION BY t.session_id) AS session_end,
       coalesce(se.cwd, '') AS cwd, coalesce(se.git_branch, '') AS git_branch,
       coalesce(se.parent_session_id, '') AS parent_session_id
FROM t
LEFT JOIN sess se USING (session_id, filename)
ANTI JOIN done d ON d.session_id = t.session_id AND d.run = t.run
WHERE t.t1 >= getvariable('oldest')
);

CREATE OR REPLACE MACRO s(k, v) AS json_object('key', k, 'value', json_object('stringValue', v::VARCHAR));
-- An attribute that is left out when it has no value; attrs() drops them.
CREATE OR REPLACE MACRO s_opt(k, v) AS CASE WHEN coalesce(v, '') <> '' THEN s(k, v) END;
CREATE OR REPLACE MACRO attrs(l) AS to_json(list_filter(l, lambda x: x IS NOT NULL));
CREATE OR REPLACE MACRO i(k, v) AS json_object('key', k, 'value', json_object('intValue', v::VARCHAR));
CREATE OR REPLACE MACRO ns(t) AS epoch_ns(t)::VARCHAR;
-- A message as the GenAI conventions' gen_ai.input/output.messages hold it.
CREATE OR REPLACE MACRO messages(k, role, text) AS
    CASE WHEN text IS NOT NULL
         THEN s(k, json_array(json_object('role', role, 'parts',
                  json_array(json_object('type', 'text', 'content', text))))) END;

CREATE OR REPLACE TEMP TABLE spans AS
-- Root: the whole run.
SELECT u.session_id, u.run, u.runtime, u.trace_id, u.root_id AS span_id,
       json_object(
         'traceId', u.trace_id, 'spanId', u.root_id,
         -- Named so a list of runs reads at a glance: agent, project, and
         -- what woke it (gen_ai.operation.name still says invoke_agent).
         'name', u.runtime || ' · ' || coalesce(nullif(regexp_extract(u.cwd, '([^/]+)/?$', 1), ''), 'unknown project')
                 || CASE WHEN u.wake_trigger = 'turn' THEN ' · prompt' ELSE ' · wake-up' END,
         'kind', 1,
         'startTimeUnixNano', ns(u.t0), 'endTimeUnixNano', ns(u.t1),
         'attributes', attrs([
           s('gen_ai.operation.name', 'invoke_agent'),
           s('gen_ai.agent.name', u.runtime),
           s('gen_ai.conversation.id', u.session_id),
           s('gen_ai.request.model', coalesce(u.model, '')),
           i('gen_ai.usage.input_tokens', u.ti + u.tcr + u.tcw),
           i('gen_ai.usage.output_tokens', u.tout),
           i('gen_ai.usage.cache_read.input_tokens', u.tcr),
           i('gen_ai.usage.cache_creation.input_tokens', u.tcw),
           s('agent.trigger', CASE u.wake_trigger WHEN 'turn' THEN 'user' ELSE 'harness' END),
           i('agent.turn', u.turn),
           i('agent.run', u.run),
           i('agent.model_calls', u.model_calls),
           i('agent.tool_calls', u.tool_calls),
           s('process.working_directory', u.cwd),
           s_opt('vcs.ref.head.name', u.git_branch),
           s_opt('agent.parent_session_id', u.parent_session_id),
           s('agent.log.file', u.filename),
           s('agent.log.record_id', u.record_id),
           messages('gen_ai.input.messages', 'user', u.prompt)]),
         'status', CASE WHEN u.has_error
                        THEN json_object('code', 2, 'message', coalesce(u.error_text, ''))
                        ELSE json_object('code', 0) END) AS span
FROM runs u
UNION ALL
-- One `chat` span per model response: from the previous record in the run
-- (the wake-up or the last tool result) until the response was written.
SELECT u.session_id, u.run, u.runtime, u.trace_id,
       left(md5(r.session_id || ':' || r.source_seq), 16) AS span_id,
       json_object(
         'traceId', u.trace_id, 'spanId', left(md5(r.session_id || ':' || r.source_seq), 16),
         'parentSpanId', u.root_id,
         'name', 'chat ' || coalesce(r.model, 'unknown'), 'kind', 3,
         'startTimeUnixNano', ns(r.prev_ts), 'endTimeUnixNano', ns(r.ts),
         'attributes', attrs([
           s('gen_ai.operation.name', 'chat'),
           s('gen_ai.conversation.id', u.session_id),
           s('process.working_directory', u.cwd),
           s('gen_ai.request.model', coalesce(r.model, '')),
           i('gen_ai.usage.input_tokens', coalesce(r.tokens_input, 0) + coalesce(r.tokens_cache_read, 0) + coalesce(r.tokens_cache_write, 0)),
           i('gen_ai.usage.output_tokens', coalesce(r.tokens_output, 0)),
           i('gen_ai.usage.cache_read.input_tokens', coalesce(r.tokens_cache_read, 0)),
           i('gen_ai.usage.cache_creation.input_tokens', coalesce(r.tokens_cache_write, 0)),
           i('agent.tool_calls', r.tool_calls),
           s_opt('error.type', r.error_text),
           s('agent.log.file', r.filename),
           s('agent.log.record_id', r.record_id),
           messages('gen_ai.output.messages', 'assistant', r.agent_text)]),
         'status', CASE WHEN r.has_error
                        THEN json_object('code', 2, 'message', coalesce(r.error_text, ''))
                        ELSE json_object('code', 0) END) AS span
FROM rec r
JOIN runs u USING (session_id, run)
WHERE r.actor = 'agent' AND NOT r.wakes AND r.prev_ts >= u.t0
UNION ALL
-- One `execute_tool` span per tool call, from the call to its result.
SELECT u.session_id, u.run, u.runtime, u.trace_id,
       left(md5(c.session_id || ':' || c.call_id), 16) AS span_id,
       json_object(
         'traceId', u.trace_id, 'spanId', left(md5(c.session_id || ':' || c.call_id), 16),
         'parentSpanId', u.root_id,
         'name', 'execute_tool ' || c.tool, 'kind', 1,
         'startTimeUnixNano', ns(c.ts::TIMESTAMPTZ), 'endTimeUnixNano', ns(r.ts::TIMESTAMPTZ),
         'attributes', attrs([
           s('gen_ai.operation.name', 'execute_tool'),
           s('gen_ai.conversation.id', u.session_id),
           s('process.working_directory', u.cwd),
           s('gen_ai.tool.name', c.tool),
           s('gen_ai.tool.call.id', c.call_id),
           s('agent.log.file', c.filename),
           s('agent.log.record_id', c.record_id),
           s_opt('gen_ai.tool.call.arguments', c.tool_input),
           CASE WHEN c.verdict = 'keep' THEN s_opt('gen_ai.tool.call.result', r.result) END]),
         'status', json_object('code', CASE WHEN r.is_error THEN 2 ELSE 0 END)) AS span
FROM ev c
JOIN rec cr ON cr.session_id = c.session_id AND cr.source_seq = c.source_seq
JOIN (
    -- A result can span several events; take the first and any error.
    SELECT session_id, call_id, min(ts) AS ts, bool_or(is_error) AS is_error,
           string_agg(text, chr(10) ORDER BY source_seq) AS result
    FROM ev WHERE kind = 'tool_result' GROUP BY ALL
) r ON r.session_id = c.session_id AND r.call_id = c.call_id
JOIN runs u ON u.session_id = c.session_id AND u.run = cr.run
WHERE c.kind = 'tool_call';

-- The root waits for its run to finish; spans already sent are not sent again.
DELETE FROM spans WHERE (session_id, run, span_id) IN (
    SELECT (session_id, run, root_id) FROM runs WHERE NOT finished);
DELETE FROM spans WHERE (session_id, run, span_id) IN (SELECT (session_id, run, span_id) FROM sent_spans);

-- Batch whole runs into requests of about spans_per_request spans. The
-- batching is deterministic, so a resent request is deduplicated by sigiro.
CREATE OR REPLACE TEMP TABLE batches AS
WITH sized AS (
    SELECT session_id, run, runtime, count(*) AS n FROM spans GROUP BY ALL
)
SELECT session_id, run, runtime,
       dense_rank() OVER (ORDER BY runtime, (s // getvariable('spans_per_request'))) AS req
FROM (SELECT *, sum(n) OVER (PARTITION BY runtime ORDER BY session_id, run) AS s FROM sized);

CREATE OR REPLACE TEMP TABLE requests AS
    -- A request holds one runtime's runs, so it has one service.name. The
    -- spans are joined as text: json_group_array parses each one again and
    -- needed over 2 GB for 64 MB of spans.
    SELECT b.req,
           '{"resourceSpans":[{"resource":'
             || json_object('attributes', json_array(
                  s('service.name', any_value(b.runtime)),
                  s('telemetry.source', 'agent-session-logs')))::VARCHAR
             || ',"scopeSpans":[{"scope":'
             || json_object('name', 'sigiro.agent_logs', 'version', '0.1.0')::VARCHAR
             || ',"spans":[' || string_agg(sp.span::VARCHAR, ',') || ']}]}]}' AS body,
           count(*) AS spans
    FROM spans sp JOIN batches b USING (session_id, run, runtime)
    GROUP BY b.req;

CREATE OR REPLACE TEMP TABLE request_runs AS
    SELECT DISTINCT b.req, b.session_id, b.run
    FROM batches b JOIN runs u USING (session_id, run) WHERE u.finished;

CREATE OR REPLACE TEMP TABLE request_spans AS
    SELECT b.req, sp.session_id, sp.run, sp.span_id
    FROM spans sp JOIN batches b USING (session_id, run, runtime)
    JOIN runs u USING (session_id, run) WHERE NOT u.finished;
