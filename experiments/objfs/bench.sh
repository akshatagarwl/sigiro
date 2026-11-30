#!/usr/bin/env bash
# Compare write paths for sigiro-shaped ingest.
#
#   bench.sh <target> [batches=500] [rows=100]
#   bench.sh <target> bulk [rows=10000000]
#
# Targets:
#   native        a plain .duckdb file
#   ducklake      DuckLake, local DuckDB catalog, local data, inlining 1000
#                 (sigiro's local mode)
#   objfs         duckdb_object_storage on local disk
#   ducklake-s3   DuckLake, local catalog, data in S3, inlining 1000
#   objfs-s3      duckdb_object_storage on S3
#
# The S3 targets expect `rustfs.sh` running (PORT, default 39930).
#
# Small mode runs <batches> autocommitted INSERTs of <rows> log rows each, the
# shape of sigiro's per-request commits, then CHECKPOINT, then reopens the
# database in a fresh process and counts the rows. Bulk mode repeats the
# extension's own write benchmark: one CREATE TABLE AS plus CHECKPOINT.
#
# Prints one TSV line:
#   target mode batches rows p50_ms p99_ms max_ms total_s rows_per_s
#   checkpoint_ms reopen_ms reopened_rows files bytes
set -euo pipefail

target=$1
if [[ ${2:-} == bulk ]]; then
  mode=bulk batches=1 rows=${3:-10000000}
else
  mode=small batches=${2:-500} rows=${3:-100}
fi

here=$(cd "$(dirname "$0")" && pwd)
duckdb=${DUCKDB:-$("$here/duckdb.sh")}
work=$(mktemp -d "${TMPDIR:-/tmp}/objfs-bench.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"

port=${PORT:-39930}
bucket=objfs-bench
prefix=run-$(date +%s)-$$

s3_secret="LOAD httpfs;
CREATE SECRET bench (TYPE S3, KEY_ID 'rustfsadmin', SECRET 'rustfsadmin',
  REGION 'us-east-1', ENDPOINT '127.0.0.1:$port', USE_SSL false, URL_STYLE 'path');"

case $target in
native)
  attach="ATTACH '$work/native.duckdb' AS db;"
  ;;
ducklake)
  attach="LOAD ducklake;
ATTACH 'ducklake:$work/catalog.ducklake' AS db (DATA_PATH '$work/data/');"
  ;;
objfs)
  attach="LOAD duckdb_object_storage;
SET duckdb_objfs_root = '$work/objfs';
ATTACH 'duckdb_objfs://bench.db' AS db;"
  ;;
ducklake-s3)
  attach="$s3_secret
LOAD ducklake;
ATTACH 'ducklake:$work/catalog.ducklake' AS db (DATA_PATH 's3://$bucket/$prefix/');"
  ;;
objfs-s3)
  attach="$s3_secret
LOAD duckdb_object_storage;
SET duckdb_objfs_backend = 's3';
SET duckdb_objfs_bucket = '$bucket';
SET duckdb_objfs_root = '$prefix';
ATTACH 'duckdb_objfs://bench.db' AS db;"
  ;;
*)
  echo "unknown target: $target" >&2
  exit 2
  ;;
esac

inlining=""
[[ $target == ducklake* ]] && inlining="CALL db.set_option('data_inlining_row_limit', 1000);"

select="SELECT TIMESTAMPTZ '2026-01-01' + to_microseconds(range) AS timestamp,
  'svc-' || (range % 7) AS service_name, 'INFO' AS severity,
  'request ' || range || ' handled in ' || (hash(range) % 100) || 'ms' AS body,
  '{\"k\":' || range || '}' AS attributes
FROM range($rows)"

{
  echo "$attach"
  echo "$inlining"
  echo ".timer on"
  if [[ $mode == bulk ]]; then
    echo "CREATE TABLE db.logs AS $select;"
  else
    echo "CREATE TABLE db.logs (timestamp TIMESTAMPTZ, service_name VARCHAR,
      severity VARCHAR, body VARCHAR, attributes VARCHAR);"
    for _ in $(seq "$batches"); do
      echo "INSERT INTO db.logs $select;"
    done
  fi
  echo "CHECKPOINT db;"
} >write.sql

{
  echo "$attach"
  echo ".timer on"
  echo "SELECT count(*) FROM db.logs;"
} >read.sql

"$duckdb" -no-agent -noheader -list <write.sql >write.out 2>&1 || {
  tail -5 write.out >&2
  exit 1
}
"$duckdb" -no-agent -noheader -list <read.sql >read.out 2>&1 || {
  tail -5 read.out >&2
  exit 1
}

# Timer lines, in statement order: [CREATE TABLE], inserts..., CHECKPOINT.
times() { grep -a '^Run Time' "$1" | awk '{print $5}'; }
times write.out >write.times
times read.out >read.times

if [[ $mode == bulk ]]; then
  writes=$(head -1 write.times)
else
  writes=$(sed -n "2,$((batches + 1))p" write.times)
fi
stats=$(echo "$writes" | sort -g | awk -v rows="$rows" -v n="$batches" '
  { v[NR] = $1; sum += $1 }
  END {
    p50 = v[int((NR + 1) * 0.50)]; p99 = v[int((NR - 1) * 0.99) + 1]
    printf "%.2f\t%.2f\t%.2f\t%.3f\t%.0f", p50 * 1000, p99 * 1000, v[NR] * 1000, sum, rows * n / sum
  }')
checkpoint=$(tail -1 write.times | awk '{printf "%.1f", $1 * 1000}')
reopen=$(tail -1 read.times | awk '{printf "%.1f", $1 * 1000}')
reopened=$(grep -a -v '^Run Time' read.out | grep -E '^[0-9]+$' | tail -1)

files=$(find "$work" -type f ! -name '*.sql' ! -name '*.out' ! -name '*.times' | wc -l)
bytes=$(find "$work" -type f ! -name '*.sql' ! -name '*.out' ! -name '*.times' -printf '%s\n' |
  awk '{s += $1} END {print s + 0}')
if [[ $target == *-s3 ]]; then
  read -r s3files s3bytes < <("$duckdb" -no-agent -noheader -csv -separator ' ' -c "$s3_secret
    SELECT count(*), coalesce(sum(size), 0) FROM read_blob('s3://$bucket/$prefix/**');" | tail -1)
  files=$((files + s3files)) bytes=$((bytes + s3bytes))
fi

printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
  "$target" "$mode" "$batches" "$rows" "$stats" "$checkpoint" "$reopen" "$reopened" "$files" "$bytes"
