-- Writes one span sample three ways: span_attributes as VARCHAR JSON (today),
-- as an auto-shredded VARIANT, and as VARCHAR plus hand-promoted typed
-- columns (the #93 approach, the upper bound). run.sh creates the `sample`
-- table first, because a sample size cannot come from a variable.
SET threads = 8;

COPY (SELECT * FROM sample)
TO 'out/a_json.parquet' (FORMAT parquet, COMPRESSION zstd);

COPY (
    SELECT * REPLACE (span_attributes::JSON::VARIANT AS span_attributes)
    FROM sample
) TO 'out/b_variant.parquet' (FORMAT parquet, COMPRESSION zstd);

COPY (
    SELECT *,
        span_attributes ->> '$."gen_ai.tool.name"' AS tool_name,
        (span_attributes ->> '$."pi.tool.execution.duration_ms"')::DOUBLE AS tool_ms,
        span_attributes ->> '$."messaging.system"' AS messaging_system,
        span_attributes ->> '$."gen_ai.request.model"' AS request_model,
        (span_attributes ->> '$."gen_ai.usage.input_tokens"')::BIGINT AS input_tokens
    FROM sample
) TO 'out/c_promoted.parquet' (FORMAT parquet, COMPRESSION zstd);
