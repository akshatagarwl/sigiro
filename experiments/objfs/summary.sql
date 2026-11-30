-- Medians per workload and target from matrix.sh's results.tsv:
--   duckdb -c ".read summary.sql"   (run beside results.tsv)
WITH r AS (
  SELECT * FROM read_csv('results.tsv', delim = '\t', header = true)
),
base AS (
  SELECT mode, rows, median(rows_per_s) AS native
  FROM r WHERE target = 'native' GROUP BY mode, rows
)
SELECT r.mode, r.rows, r.target,
  count(*) AS reps,
  median(p50_ms) AS p50_ms,
  median(p99_ms) AS p99_ms,
  round(median(rows_per_s)) AS rows_per_s,
  round(median(rows_per_s) / any_value(base.native), 2) AS x_native,
  median(checkpoint_ms) AS checkpoint_ms,
  median(files) AS files,
  round(median(bytes) / 1e6, 1) AS mb,
  bool_and(reopened_rows = r.batches * r.rows) AS rows_ok
FROM r JOIN base USING (mode, rows)
GROUP BY r.mode, r.rows, r.target
ORDER BY r.mode DESC, r.rows,
  list_position(['native', 'ducklake', 'objfs', 'ducklake-s3', 'objfs-s3'], r.target);
