-- Splits the VARIANT read cost of one shredded key into its parts: the scan
-- (projection only), the direct VARCHAR cast (duckdb#27190), the JSON route,
-- and the effect of `{}` rows (duckdb#29272). Run after run.sh, single thread.
.timer on
SET threads = 1;

COPY (
    SELECT * REPLACE (CASE WHEN span_attributes = '{}' THEN NULL ELSE span_attributes END::JSON::VARIANT AS span_attributes)
    FROM 'out/a_json.parquet'
) TO 'out/b_no_empty.parquet' (FORMAT parquet, COMPRESSION zstd);

-- P1 scan only
SELECT count(span_attributes."gen_ai.tool.name") FROM 'out/b_variant.parquet';
-- P2 scan only, no {} rows
SELECT count(span_attributes."gen_ai.tool.name") FROM 'out/b_no_empty.parquet';
-- P3 direct cast
SELECT count(span_attributes."gen_ai.tool.name"::VARCHAR) FROM 'out/b_no_empty.parquet';
-- P4 cast through JSON
SELECT count(span_attributes."gen_ai.tool.name"::JSON::VARCHAR) FROM 'out/b_no_empty.parquet';
-- P5 group by direct cast
SELECT span_attributes."gen_ai.tool.name"::VARCHAR k, count(*) FROM 'out/b_no_empty.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 1;
-- P6 JSON text baseline
SELECT span_attributes ->> '$."gen_ai.tool.name"' k, count(*) FROM 'out/a_json.parquet' GROUP BY 1 ORDER BY 2 DESC LIMIT 1;
-- P7 rare key scan only (absent from some row groups)
SELECT count(span_attributes."gen_ai.usage.input_tokens") FROM 'out/b_no_empty.parquet';
