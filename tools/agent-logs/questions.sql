-- Questions to ask sigiro about your coding agents once sigiro-agent-logs has
-- run. Paste one into the dashboard's SQL page, `POST /v1/query`, or hand the
-- file to your agent through sigiro's MCP endpoint (/mcp). Each is bounded to the last 7 days.

-- name: where-time-went
-- Where did the agents' working time go: waiting on the model, running
-- tools, or in between (the harness, compaction, retries)? Tool time counts
-- each call, so parallel calls can add up to more than the wall clock.
SELECT count(*) FILTER (WHERE op = 'invoke_agent') AS runs,
       round(sum(duration) FILTER (WHERE op = 'invoke_agent') / 3.6e9, 1) AS run_hours,
       round(sum(duration) FILTER (WHERE op = 'chat') / 3.6e9, 1) AS model_hours,
       round(sum(duration) FILTER (WHERE op = 'execute_tool') / 3.6e9, 1) AS tool_hours,
       round(median(duration) FILTER (WHERE op = 'chat') / 1e6, 1) AS model_call_p50_s,
       round(median(duration) FILTER (WHERE op = 'invoke_agent') / 1e6, 1) AS run_p50_s
FROM (
    SELECT span_attributes->>'gen_ai.operation.name' AS op, duration
    FROM sigiro_spans
    WHERE timestamp > now() - INTERVAL 7 DAY
      AND resource_attributes->>'telemetry.source' = 'agent-session-logs'
);

-- name: slowest-tools
-- Which tools cost the most waiting, and how often they fail.
SELECT span_attributes->>'gen_ai.tool.name' AS tool,
       count(*) AS calls,
       round(sum(duration) / 3.6e9, 1) AS hours,
       round(median(duration) / 1e6, 2) AS p50_s,
       round(quantile_cont(duration, 0.95) / 1e6, 1) AS p95_s,
       count(*) FILTER (WHERE status_code = 2) AS failed
FROM sigiro_spans
WHERE timestamp > now() - INTERVAL 7 DAY
  AND span_attributes->>'gen_ai.operation.name' = 'execute_tool'
GROUP BY 1 ORDER BY hours DESC LIMIT 15;

-- name: model-failures
-- Model calls that failed, and how long each kind hung before it failed.
SELECT status_message AS error,
       count(*) AS calls,
       round(sum(duration) / 6e7, 1) AS minutes_lost,
       round(max(duration) / 6e7, 1) AS worst_min
FROM sigiro_spans
WHERE timestamp > now() - INTERVAL 7 DAY
  AND span_attributes->>'gen_ai.operation.name' = 'chat'
  AND status_code = 2
GROUP BY 1 ORDER BY minutes_lost DESC LIMIT 10;

-- name: projects
-- Agent time and tokens per project.
SELECT span_attributes->>'process.working_directory' AS project,
       count(*) AS runs,
       round(sum(duration) / 3.6e9, 1) AS hours,
       sum((span_attributes->>'gen_ai.usage.output_tokens')::BIGINT) AS output_tokens,
       sum((span_attributes->>'gen_ai.usage.input_tokens')::BIGINT) AS input_tokens
FROM sigiro_spans
WHERE timestamp > now() - INTERVAL 7 DAY
  AND span_attributes->>'gen_ai.operation.name' = 'invoke_agent'
GROUP BY 1 ORDER BY hours DESC LIMIT 15;

-- name: slowest-runs
-- The longest runs, with how their time split. Open a trace_id in the
-- dashboard's trace view to see the waterfall.
SELECT r.trace_id, r.span_name, round(r.duration / 6e7, 1) AS minutes,
       round(sum(c.duration) FILTER (WHERE c.span_attributes->>'gen_ai.operation.name' = 'chat') / 6e7, 1) AS model_min,
       round(sum(c.duration) FILTER (WHERE c.span_attributes->>'gen_ai.operation.name' = 'execute_tool') / 6e7, 1) AS tool_min,
       r.timestamp
FROM sigiro_spans r
JOIN sigiro_spans c ON c.trace_id = r.trace_id AND c.parent_span_id = r.span_id
WHERE r.timestamp > now() - INTERVAL 7 DAY AND c.timestamp > now() - INTERVAL 7 DAY
  AND r.span_attributes->>'gen_ai.operation.name' = 'invoke_agent'
GROUP BY r.trace_id, r.span_name, r.duration, r.timestamp
ORDER BY r.duration DESC LIMIT 10;
