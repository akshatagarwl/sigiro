#!/usr/bin/env bash
# Ingest COMMITS batches of BATCH spans into DESIGN, one commit per batch, the
# way a writer with group commit acknowledges requests. The rows of all
# batches cover one hour of event time.
#
#   ./ingest.sh DESIGN BATCH COMMITS [RUN]
#
# Prints one TSV line:
#   design latency_ms batch commits p50 p99 max total_s rows_s
#   put get head list_or_other s3_objects s3_bytes local_bytes data_files run
# Needs env.sh running. RUN (default generated) names the S3 prefix, local
# directory and catalog schema, so query.sh can read the result later.
set -euo pipefail
source "$(dirname "$0")/common.sh"

design=$1 batch=$2 commits=$3
run=${4:-$design-$batch-$(date +%s)-$$}
latency=$(curl -fs http://127.0.0.1:39953/proxies/s3/toxics | jq '[.[].attributes.latency] | add // 0')
step=$((3600000000 / (batch * commits)))
((step > 0)) || step=1
out=${TEL_OUT:-$HOME/.cache/tel-out}/$run
mkdir -p "$out"

{
  echo "CALL enable_logging('HTTP', storage = 'memory');"
  attach "$design" "$run"
  echo "CREATE TABLE IF NOT EXISTS db.spans AS $(spans 0 0 1);"
  echo ".timer on"
  for ((c = 0; c < commits; c++)); do
    echo "INSERT INTO db.spans $(spans $((c * batch)) "$batch" "$step");"
  done
  echo ".timer off"
  echo ".mode csv"
  echo ".headers off"
  echo "SELECT 'rows', count(*) FROM db.spans;"
  echo "SELECT 'http', request.type, count(*) FROM duckdb_logs_parsed('HTTP') GROUP BY ALL;"
  [[ $design == objfs* ]] && echo "SELECT 'objfs', * FROM duckdb_objfs_io_stats();"
  # A Postgres catalog lives in a schema named after the run.
  catalog=__ducklake_metadata_db
  [[ $design == lake-pg* ]] && catalog+=.${run//-/_}
  [[ $design == lake* ]] && echo "SELECT 'files', count(*) FROM $catalog.ducklake_data_file;"
} >"$out/ingest.sql"

start=$(date +%s.%N)
"$duckdb" -no-agent <"$out/ingest.sql" 2>"$out/ingest.err" | tr -d '\r' >"$out/ingest.out" || {
  echo "ingest failed: $(tail -3 "$out/ingest.err")" >&2
  exit 1
}
end=$(date +%s.%N)

read -r p50 p99 max sum _ < <(timings "$out/ingest.out")
rows=$(awk -F, '$1 == "rows" {print $2}' "$out/ingest.out")
((rows == batch * commits)) || echo "warning: $rows rows, expected $((batch * commits))" >&2

http() { awk -F, -v t="$1" '$1 == "http" && $2 == t {print $3}' "$out/ingest.out"; }
put=$(http PUT) get=$(http GET) head=$(http HEAD) other=$(awk -F, '$1 == "http" && $2 !~ /^(PUT|GET|HEAD)$/ {s += $3} END {print s + 0}' "$out/ingest.out")
if [[ $design == objfs* ]]; then
  # duckdb_object_storage talks to S3 itself; httpfs never sees its requests.
  put=$(awk -F, '$1 == "objfs" && $2 == "write" {print $3}' "$out/ingest.out")
  get=$(awk -F, '$1 == "objfs" && $2 == "read" {print $3}' "$out/ingest.out")
  head=$(awk -F, '$1 == "objfs" && $2 == "stat" {print $3}' "$out/ingest.out")
  other=$(awk -F, '$1 == "objfs" && ($2 == "list" || $2 == "delete") {s += $3} END {print s + 0}' "$out/ingest.out")
fi
files=$(awk -F, '$1 == "files" {print $2}' "$out/ingest.out")

read -r objects bytes < <("$duckdb" -no-agent -csv -noheader -c "$(s3_secret "$S3_DIRECT")
SELECT count(*), coalesce(sum(size), 0) FROM read_blob('s3://$BUCKET/$run/**');" 2>/dev/null | tail -n 1 | tr ',\r' ' ' || echo "0 0")
local_bytes=$(du -sb "${TEL_WORK:-$HOME/.cache/tel-work}/$run" | cut -f1)

total=$(awk -v a="$start" -v b="$end" 'BEGIN {print b - a}')
rate=$(awk -v r="$rows" -v s="$sum" 'BEGIN {printf "%.0f", r / (s / 1000)}')
printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%.2f\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
  "$design" "$latency" "$batch" "$commits" "$p50" "$p99" "$max" "$total" "$rate" \
  "${put:-0}" "${get:-0}" "${head:-0}" "${other:-0}" "${objects:-0}" "${bytes:-0}" "$local_bytes" "${files:-NA}" "$run"
