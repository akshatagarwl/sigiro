-- The same four questions against each layout. Keys cover a common key
-- (~97% of spans), a mid one (~3%) and a rare one (~0.6%).
.timer on
SET threads = 8;

-- Q1 common key: spans per tool
SELECT span_attributes ->> '$."gen_ai.tool.name"' k, count(*) FROM 'out/a_json.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 5;
SELECT span_attributes."gen_ai.tool.name"::VARCHAR k, count(*) FROM 'out/b_variant.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 5;
SELECT tool_name k, count(*) FROM 'out/c_promoted.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 5;

-- Q2 common numeric: p95 tool time per tool
SELECT span_attributes ->> '$."gen_ai.tool.name"' k, quantile_cont((span_attributes ->> '$."pi.tool.execution.duration_ms"')::DOUBLE, 0.95) FROM 'out/a_json.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 5;
SELECT span_attributes."gen_ai.tool.name"::VARCHAR k, quantile_cont(span_attributes."pi.tool.execution.duration_ms"::DOUBLE, 0.95) FROM 'out/b_variant.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 5;
SELECT tool_name k, quantile_cont(tool_ms, 0.95) FROM 'out/c_promoted.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 5;

-- Q3 mid key filter
SELECT count(*) FROM 'out/a_json.parquet' WHERE span_attributes ->> '$."messaging.system"' = 'kafka';
SELECT count(*) FROM 'out/b_variant.parquet' WHERE span_attributes."messaging.system"::VARCHAR = 'kafka';
SELECT count(*) FROM 'out/c_promoted.parquet' WHERE messaging_system = 'kafka';

-- Q4 rare keys: input tokens per model
SELECT span_attributes ->> '$."gen_ai.request.model"' m, sum((span_attributes ->> '$."gen_ai.usage.input_tokens"')::BIGINT) FROM 'out/a_json.parquet' WHERE span_attributes ->> '$."gen_ai.request.model"' IS NOT NULL GROUP BY 1 ORDER BY 2 DESC LIMIT 5;
SELECT span_attributes."gen_ai.request.model"::VARCHAR m, sum(span_attributes."gen_ai.usage.input_tokens"::BIGINT) FROM 'out/b_variant.parquet' WHERE span_attributes."gen_ai.request.model" IS NOT NULL GROUP BY 1 ORDER BY 2 DESC LIMIT 5;
SELECT request_model m, sum(input_tokens) FROM 'out/c_promoted.parquet' WHERE request_model IS NOT NULL GROUP BY 1 ORDER BY 2 DESC LIMIT 5;
