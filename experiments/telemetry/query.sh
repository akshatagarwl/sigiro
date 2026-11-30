#!/usr/bin/env bash
# Run the telemetry query set against a dataset ingest.sh wrote. Every query
# runs in a fresh read-only process, as on a query node with a cold cache.
#
#   ./query.sh DESIGN RUN [LABEL]
#
# Prints one TSV line per query:
#   label design latency_ms query attach_ms query_ms gets get_mb rows
# gets/get_mb count object-store reads made by the query alone.
set -euo pipefail
source "$(dirname "$0")/common.sh"

design=$1 run=$2 label=${3:-$2}
latency=$(curl -fs http://127.0.0.1:39953/proxies/s3/toxics | jq '[.[].attributes.latency] | add // 0')
out=${TEL_OUT:-$HOME/.cache/tel-out}/$run
mkdir -p "$out"

# Event time covers 2026-01-01 00:00 to 01:00 UTC. With the 10M-row datasets
# of query-matrix.sh, trace 123456 (rows 987,648-987,655) is at about 00:06.
queries=(
  "recent|SELECT service_name, count(*), avg((status_code = 2)::INT) FROM db.spans WHERE timestamp >= TIMESTAMPTZ '2026-01-01 00:55:00+00' GROUP BY 1"
  "p99|SELECT span_name, quantile_cont(duration, 0.99) FROM db.spans GROUP BY 1 ORDER BY 2 DESC LIMIT 10"
  "errors|SELECT * FROM db.spans WHERE status_code = 2 AND service_name = 'svc-0' ORDER BY timestamp DESC LIMIT 100"
  "trace|SELECT * FROM db.spans WHERE trace_id = md5('123456')"
  "trace_window|SELECT * FROM db.spans WHERE trace_id = md5('123456') AND timestamp BETWEEN TIMESTAMPTZ '2026-01-01 00:05:00+00' AND TIMESTAMPTZ '2026-01-01 00:07:00+00'"
  "attr_search|SELECT count(*) FROM db.spans WHERE span_attributes LIKE '%\"user.id\":\"u-4242\"%'"
  "count|SELECT count(*) FROM db.spans"
)

reads() {
  if [[ $design == objfs* ]]; then
    echo "SELECT 'mark', request_count, coalesce(bytes, 0) FROM duckdb_objfs_io_stats() WHERE operation = 'read';"
  else
    echo "SELECT 'mark', count(*), coalesce(sum(response.headers['content-length']::BIGINT), 0) FROM duckdb_logs_parsed('HTTP') WHERE request.type = 'GET';"
  fi
}

for q in "${queries[@]}"; do
  name=${q%%|*}
  {
    echo "CALL enable_logging('HTTP', storage = 'memory');"
    echo ".timer on"
    attach "$design" "$run" READ_ONLY
    echo ".timer off"
    reads
    echo ".timer on"
    echo "SELECT 'rows', count(*) FROM (${q#*|});"
    echo ".timer off"
    reads
  } >"$out/q-$name.sql"
  "$duckdb" -no-agent -csv -noheader <"$out/q-$name.sql" 2>"$out/q-$name.err" | tr -d '\r' >"$out/q-$name.out" || {
    echo "query $name failed: $(tail -3 "$out/q-$name.err")" >&2
    continue
  }
  awk -F, -v label="$label" -v design="$design" -v lat="$latency" -v name="$name" '
    /^Run Time/ { v = $0; sub(/.*real /, "", v); sub(/ .*/, "", v); t[++k] = v }
    $1 == "mark" { g[++m] = $2; b[m] = $3 }
    $1 == "rows" { rows = $2 }
    END {
      a = 0; for (i = 1; i < k; i++) a += t[i]
      printf "%s\t%s\t%s\t%s\t%.0f\t%.0f\t%d\t%.1f\t%s\n", label, design, lat, name, a * 1000, t[k] * 1000, g[2] - g[1], (b[2] - b[1]) / 1e6, rows
    }' "$out/q-$name.out"
done
