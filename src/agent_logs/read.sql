-- Read coding-agent session logs into `ev` (one row per event: a message, a
-- tool call, a tool result, a harness error) and `sess` (one row per session
-- file), with the quackie_stack extension's read_session_events and
-- read_session_list.
--
-- Kept: names, times, token counts, ids, the first 160 characters of a
-- harness error line, and, when the variable `content` is true, the text
-- content.rs keeps: the user's prompts and the model's replies (`text`), each
-- tool call's input (`tool_input`) and what it is kept with (`verdict`), and
-- each tool result's output (`text`), redacted and clipped by the
-- sigiro_redact, sigiro_tool_input and sigiro_tool_verdict functions before
-- they are stored here. Reasoning, system prompts and harness messages are
-- never kept. The event's record id (`record_id`) points back to the log.
CREATE TABLE ev (
    session_id VARCHAR, runtime VARCHAR, filename VARCHAR, source_seq BIGINT,
    record_id VARCHAR, ts VARCHAR, turn BIGINT, trigger VARCHAR, actor VARCHAR,
    kind VARCHAR, tool VARCHAR, call_id VARCHAR, model VARCHAR,
    tokens_input BIGINT, tokens_output BIGINT, tokens_cache_read BIGINT,
    tokens_cache_write BIGINT, is_error BOOLEAN, error_text VARCHAR,
    text VARCHAR, tool_input VARCHAR, verdict VARCHAR
);
CREATE TABLE sess (
    session_id VARCHAR, filename VARCHAR, cwd VARCHAR, git_branch VARCHAR,
    parent_session_id VARCHAR
);

-- The text an event is kept with, the same for every agent.
CREATE MACRO kept_text(kind, actor, content) AS
    CASE WHEN getvariable('content')
              AND ((kind = 'message' AND actor IN ('user', 'agent')) OR kind = 'tool_result')
         THEN sigiro_redact(content) END;
CREATE MACRO kept_input(kind, tool, data) AS
    CASE WHEN getvariable('content') AND kind = 'tool_call'
         THEN sigiro_tool_input(tool, coalesce(data -> '$.input', 'null')::VARCHAR) END;
CREATE MACRO kept_verdict(kind, tool, data) AS
    CASE WHEN getvariable('content') AND kind = 'tool_call'
         THEN sigiro_tool_verdict(tool, coalesce(data -> '$.input', 'null')::VARCHAR) END;

-- @@ pi
-- pi (~/.pi/agent/sessions): one record per line, an assistant message per
-- model response. No window or sort here: one would hold every event of the
-- file at once, so derive.sql does such work on `ev` instead.
INSERT INTO ev
SELECT session_id, 'pi', filename, source_seq, source_id, ts, turn, trigger, actor, kind, tool, call_id,
       model, tokens_input, tokens_output, tokens_cache_read, tokens_cache_write,
       CASE WHEN kind = 'tool_result' THEN coalesce(TRY_CAST(data ->> '$.is_error' AS BOOLEAN), false) END,
       CASE WHEN kind = 'error' THEN left(content, 160) END,
       kept_text(kind, actor, content), kept_input(kind, tool, data), kept_verdict(kind, tool, data)
FROM read_session_events({files}, runtime := 'pi');

INSERT INTO sess
SELECT session_id, filename, cwd, git_branch, parent_session_id
FROM read_session_list({files}) WHERE runtime = 'pi';

-- @@ claude_code
-- Claude Code (~/.claude/projects): a model response is written as one line
-- per content block, so consecutive agent events are one response: they share
-- the first one's source_seq. quackie_stack gives a response's token counts
-- to its first event only, so the sums count them once.
INSERT INTO ev
WITH e AS (
    SELECT *, count(*) FILTER (WHERE actor <> 'agent') OVER (PARTITION BY filename ORDER BY seq) AS streak
    FROM read_session_events({files}, runtime := 'claude-code')
)
SELECT session_id, 'claude_code', filename,
       CASE WHEN actor = 'agent' THEN min(source_seq) OVER (PARTITION BY filename, streak, actor = 'agent')
            ELSE source_seq END,
       source_id, ts, turn, trigger, actor, kind, tool, call_id,
       model, tokens_input, tokens_output, tokens_cache_read, tokens_cache_write,
       CASE WHEN kind = 'tool_result' THEN coalesce(TRY_CAST(data ->> '$.is_error' AS BOOLEAN), false) END,
       CASE WHEN kind = 'error' THEN left(content, 160) END,
       kept_text(kind, actor, content), kept_input(kind, tool, data), kept_verdict(kind, tool, data)
FROM e;

INSERT INTO sess
SELECT session_id, filename, cwd, git_branch, parent_session_id
FROM read_session_list({files}) WHERE runtime = 'claude-code';
