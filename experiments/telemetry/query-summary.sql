-- Medians of query.tsv per layout and query.
-- Run beside query.tsv: duckdb -c ".read query-summary.sql"
CREATE TEMP TABLE q AS
SELECT * FROM read_csv('query.tsv', delim = '\t', header = false, columns = {
  'layout': 'VARCHAR', 'design': 'VARCHAR', 'lat': 'VARCHAR', 'query': 'VARCHAR',
  'attach_ms': 'INT', 'query_ms': 'INT', 'gets': 'INT', 'get_mb': 'DOUBLE', 'rows': 'BIGINT'});

PIVOT (
  SELECT layout, query,
    format('{}+{} ms, {} GET, {} MB', median(attach_ms)::INT, median(query_ms)::INT,
      median(gets)::INT, round(median(get_mb))::INT) AS cell
  FROM q GROUP BY layout, query
) ON layout IN ('native', 'lake-local', 'lake-flush', 'lake-1s-compacted', 'lake-1s', 'objfs')
USING first(cell)
GROUP BY query
ORDER BY list_position(['recent', 'trace_window', 'trace', 'errors', 'p99', 'attr_search', 'count'], query);
