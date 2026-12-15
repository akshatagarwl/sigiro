WITH params AS (
  SELECT [{terms}] AS terms, now() - INTERVAL '{hours} hours' AS since
),
candidates AS (
  SELECT s.timestamp, s.trace_id, s.span_id, s.span_name, s.span_attributes
  FROM sigiro_spans s, params p
  WHERE s.timestamp >= p.since
    AND s.scope_name = 'sigiro.agent_logs'
    AND list_bool_or([contains(lower(s.span_attributes), lower(trim(to_json(t.term)::VARCHAR, '"'))) FOR t IN p.terms])
),
fields AS (
  SELECT c.timestamp, c.trace_id, c.span_id, c.span_name, f.field,
         otel_semconv_attr(c.span_attributes, 'gen_ai.conversation.id') AS span_session_id,
         otel_semconv_attr(c.span_attributes, 'process.working_directory') AS span_cwd,
         coalesce(nullif(array_to_string(CASE
             WHEN f.field = 'tool_output' OR NOT json_valid(f.raw) THEN NULL
             WHEN f.field = 'tool_input' THEN json_extract_string(f.raw, '$.*')
             ELSE json_extract_string(f.raw, '$[*].parts[*].content') END, chr(10)), ''), f.raw) AS text
  FROM candidates c, unnest([
    {{'field': 'prompt', 'raw': otel_semconv_attr(c.span_attributes, 'gen_ai.input.messages')}},
    {{'field': 'reply', 'raw': otel_semconv_attr(c.span_attributes, 'gen_ai.output.messages')}},
    {{'field': 'tool_input', 'raw': otel_semconv_attr(c.span_attributes, 'gen_ai.tool.call.arguments')}},
    {{'field': 'tool_output', 'raw': otel_semconv_attr(c.span_attributes, 'gen_ai.tool.call.result')}}
  ]) AS u(f)
  WHERE f.raw IS NOT NULL
),
hits AS (
  SELECT * FROM (
    SELECT fields.*, [t FOR t IN [{matches}] IF t IS NOT NULL] AS matched
    FROM fields
  ) WHERE len(matched) > 0
),
rarity AS (
  SELECT map_from_entries(list({{'k': t, 'v': ln(1 + (total - n + 0.5) / (n + 0.5))}})) AS weight
  FROM (
    SELECT t, count(*) AS n, any_value(total) AS total
    FROM (SELECT unnest(matched) AS t, (SELECT count(*) FROM hits) AS total FROM hits)
    GROUP BY t
  )
),
ranked AS (
  SELECT h.*, list_sum([r.weight[t] FOR t IN h.matched]) AS score
  FROM hits h, rarity r
  ORDER BY score DESC, h.timestamp DESC
  LIMIT {limit}
),
runs AS (
  SELECT r.trace_id,
         otel_semconv_attr(r.span_attributes, 'gen_ai.conversation.id') AS session_id,
         otel_semconv_attr(r.span_attributes, 'process.working_directory') AS cwd
  FROM sigiro_spans r, params p
  WHERE r.timestamp >= p.since - INTERVAL '1 day'
    AND r.scope_name = 'sigiro.agent_logs'
    AND coalesce(r.parent_span_id, '') = ''
    AND r.trace_id IN (SELECT trace_id FROM ranked)
)
SELECT timestamp, trace_id, span_id, span_name, session_id, cwd, field, matched, score,
       [s FOR s, i IN found IF NOT list_contains(found[1:i - 1], s)] AS snippets
FROM (
  SELECT ranked.*,
         coalesce(runs.session_id, ranked.span_session_id) AS session_id,
         coalesce(runs.cwd, ranked.span_cwd) AS cwd,
         round(ranked.score, 2) AS score,
         [regexp_extract(ranked.text, map_from_entries([(t.term, t.snippet) FOR t IN p.terms])[m])
          FOR m IN ranked.matched[1:{snippets}]] AS found
  FROM ranked LEFT JOIN runs USING (trace_id), params p
)
ORDER BY score DESC, timestamp DESC
