#!/usr/bin/env bash
# Spike: does an auto-shredded VARIANT make span attributes adaptable and fast?
# Usage: run.sh <spans parquet dir> [rows]. Reads real telemetry locally and
# prints only sizes, timings and aggregate counts.
set -euo pipefail
src="${1:?spans parquet directory}"
rows="${2:-2000000}"
cd "$(dirname "$0")"
rm -rf out && mkdir out
duckdb -no-agent out/work.duckdb \
  -c "SET threads = 8; CREATE TABLE sample AS SELECT timestamp, service_name, span_name, duration, span_attributes FROM read_parquet('$src/*.parquet', union_by_name = true) USING SAMPLE reservoir($rows ROWS) REPEATABLE (42) ORDER BY timestamp;" \
  -c ".timer on" -c ".read prepare.sql"
ls -l out/*.parquet | awk '{printf "%-24s %8.1f MB\n", $NF, $5/1e6}'
duckdb -no-agent -c "SELECT name, type, logical_type FROM parquet_schema('out/b_variant.parquet') WHERE name NOT IN ('timestamp','service_name','span_name','duration') LIMIT 60"
for run in 1 2 3; do
  echo "== run $run"
  duckdb -no-agent -c ".read queries.sql" 2>&1 | rg '^Run Time'
done
