-- Medians of ingest.tsv per design, latency and batch size.
-- Run beside ingest.tsv: duckdb -c ".read ingest-summary.sql"
CREATE TEMP TABLE r AS
SELECT * FROM read_csv('ingest.tsv', delim = '\t', header = false, columns = {
  'design': 'VARCHAR', 'lat': 'VARCHAR', 'batch': 'INT', 'commits': 'INT',
  'p50': 'INT', 'p99': 'INT', 'mx': 'INT', 'total': 'DOUBLE', 'rows_s': 'BIGINT',
  'put': 'INT', 'get': 'INT', 'head': 'INT', 'other': 'INT',
  'objects': 'BIGINT', 'bytes': 'BIGINT', 'local_bytes': 'BIGINT',
  'files': 'VARCHAR', 'run': 'VARCHAR'});

-- lat is the simulated round trip in ms, or "r2" for a real R2 bucket.
SELECT design, lat AS rtt_ms, batch, count(*) AS reps,
  median(p50)::INT AS p50_ms, median(p99)::INT AS p99_ms,
  median(rows_s)::INT AS rows_s,
  round(median((put + other) / commits), 1) AS writes_per_commit,
  round(median((get + head) / commits), 1) AS reads_per_commit,
  median((bytes + local_bytes) // (batch * commits))::INT AS bytes_per_row
FROM r
GROUP BY design, lat, batch
ORDER BY TRY_CAST(lat AS INT) NULLS LAST, batch, list_position(['native', 'lake-local', 'lake-pg-s3-inline', 'lake-pg-s3', 'objfs-s3'], design);
