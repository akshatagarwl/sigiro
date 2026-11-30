#!/usr/bin/env bash
# Time-based retention on a dataset ingest.sh wrote: delete the first 30
# minutes of the hour, run the design's maintenance, and report what the
# delete cost and how much storage came back.
#
#   ./retention.sh DESIGN RUN
#
# Prints: design run delete_ms maintenance_ms puts gets bytes_before bytes_after
set -euo pipefail
source "$(dirname "$0")/common.sh"
design=$1 run=$2
out=${TEL_OUT:-$HOME/.cache/tel-out}/$run
local_dir=${TEL_WORK:-$HOME/.cache/tel-work}/$run

stored() {
  local s3
  s3=$("$duckdb" -no-agent -csv -noheader -c "$(s3_secret "$S3_DIRECT")
SELECT coalesce(sum(size), 0) FROM read_blob('s3://$BUCKET/$run/**');" 2>/dev/null | tail -n 1 | tr -d '\r')
  echo $((${s3:-0} + $(du -sb "$local_dir" | cut -f1)))
}

case $design in
lake*)
  maintenance="CALL ducklake_expire_snapshots('db', older_than => now());
CALL ducklake_cleanup_old_files('db', cleanup_all => true);"
  ;;
*) maintenance="CHECKPOINT db;" ;;
esac

before=$(stored)
{
  echo "CALL enable_logging('HTTP', storage = 'memory');"
  attach "$design" "$run"
  echo ".timer on"
  echo "DELETE FROM db.spans WHERE timestamp < TIMESTAMPTZ '2026-01-01 00:30:00+00';"
  echo "$maintenance"
  echo ".timer off"
  echo ".mode csv"
  echo "SELECT 'http', request.type, count(*) FROM duckdb_logs_parsed('HTTP') GROUP BY ALL;"
  [[ $design == objfs* ]] && echo "SELECT 'objfs', operation, request_count FROM duckdb_objfs_io_stats();"
} >"$out/retention.sql"
"$duckdb" -no-agent <"$out/retention.sql" 2>"$out/retention.err" | tr -d '\r' >"$out/retention.out"
after=$(stored)

awk -F, -v d="$design" -v r="$run" -v b="$before" -v a="$after" '
  /^Run Time/ { v = $0; sub(/.*real /, "", v); sub(/ .*/, "", v); t[++k] = v * 1000 }
  $1 == "http" && $2 == "PUT" { p += $3 } $1 == "http" && $2 == "GET" { g += $3 }
  $1 == "objfs" && $2 == "write" { p += $3 } $1 == "objfs" && $2 == "read" { g += $3 }
  END { m = 0; for (i = 2; i <= k; i++) m += t[i]
    printf "%s\t%s\t%.0f\t%.0f\t%d\t%d\t%d\t%d\n", d, r, t[1], m, p, g, b, a }' "$out/retention.out"
