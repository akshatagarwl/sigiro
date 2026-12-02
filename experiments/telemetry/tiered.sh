#!/usr/bin/env bash
# The tiered design end to end, in one writer: acknowledge each batch after a
# commit to a local hot store, and every CYCLE batches move everything older
# than the cycle into the shared cold DuckLake (Postgres catalog, Parquet on
# S3) as one file, then drop it from the hot store.
#
#   ./tiered.sh HOT BATCH CYCLE CYCLES
#
# HOT is native (a DuckDB file) or lake-local (DuckLake, local catalog with
# inlining). COLD (env, default lake) is lake (DuckLake, Postgres catalog,
# Parquet on S3) or objfs (one duckdb_object_storage database on S3). Prints:
#   hot batch cycle cycles ack_p50 ack_p99 flush_p50 flush_max puts_per_flush cold_objects rows_ok run cold cold_mb
# cold_objects and cold_mb count every object under the run's S3 prefix. The
# cold store is laid out like ingest.sh's, so query.sh lake-pg-s3|objfs-s3 RUN
# reads it.
set -euo pipefail
source "$(dirname "$0")/common.sh"
hot=$1 batch=$2 cycle=$3 cycles=$4
cold=${COLD:-lake}
run=tier-$hot-$batch-$cycle-$(date +%s)-$$
[[ $cold == lake ]] || run=tier-$cold-$hot-$batch-$cycle-$(date +%s)-$$
out=${TEL_OUT:-$HOME/.cache/tel-out}/$run
local_dir=${TEL_WORK:-$HOME/.cache/tel-work}/$run
mkdir -p "$out" "$local_dir"
total=$((batch * cycle * cycles))
step=$((3600000000 / total))

case $hot in
native) hot_attach="ATTACH '$local_dir/hot.duckdb' AS hot;" ;;
lake-local) hot_attach="ATTACH 'ducklake:$local_dir/hot.ducklake' AS hot (DATA_PATH '$local_dir/hot/', DATA_INLINING_ROW_LIMIT 1000);" ;;
*) echo "unknown hot store: $hot" >&2; exit 2 ;;
esac

# objfs writes through its own client, so its PUTs show in its io stats, not
# in the HTTP log.
case $cold in
lake)
  cold_attach="LOAD ducklake; LOAD postgres;
ATTACH 'ducklake:postgres:$PG' AS cold (DATA_PATH 's3://$BUCKET/$run/', METADATA_SCHEMA '${run//-/_}', DATA_INLINING_ROW_LIMIT 0);"
  puts="SELECT count(*) FROM duckdb_logs_parsed('HTTP') WHERE request.type = 'PUT'"
  ;;
objfs)
  cold_attach="LOAD duckdb_object_storage;
SET duckdb_objfs_backend = 's3';
SET duckdb_objfs_bucket = '$BUCKET';
SET duckdb_objfs_root = '$run';
ATTACH 'duckdb_objfs://tel.db' AS cold;"
  puts="SELECT request_count FROM duckdb_objfs_io_stats() WHERE operation = 'write'"
  ;;
*) echo "unknown cold store: $cold" >&2; exit 2 ;;
esac

{
  echo "CALL enable_logging('HTTP', storage = 'memory');"
  echo "LOAD ducklake;"
  s3_secret
  echo "$hot_attach"
  echo "$cold_attach"
  echo "CREATE TABLE hot.spans AS $(spans 0 0 1);"
  echo "CREATE TABLE cold.spans AS $(spans 0 0 1);"
  for ((k = 0; k < cycles; k++)); do
    echo ".timer on"
    for ((c = 0; c < cycle; c++)); do
      echo "INSERT INTO hot.spans $(spans $(((k * cycle + c) * batch)) "$batch" "$step");"
    done
    echo ".timer off"
    echo "SELECT 'flush_begin', ($puts);"
    echo ".timer on"
    # DuckDB writes one attached database per transaction, so the move is two
    # commits. A real flusher records the moved range in the cold commit and
    # drops it from hot after a crash between the two.
    echo "INSERT INTO cold.spans SELECT * FROM hot.spans ORDER BY timestamp;"
    echo "DELETE FROM hot.spans;"
    echo ".timer off"
    echo "SELECT 'flush_end', ($puts);"
  done
  echo "SELECT 'rows', (SELECT count(*) FROM cold.spans), (SELECT count(*) FROM hot.spans);"
  echo "SELECT 'files', count(*), coalesce(sum(size), 0) FROM read_blob('s3://$BUCKET/$run/**');"
} >"$out/tiered.sql"

"$duckdb" -no-agent -csv -noheader <"$out/tiered.sql" 2>"$out/tiered.err" | tr -d '\r' >"$out/tiered.out" || {
  echo "tiered failed: $(tail -3 "$out/tiered.err")" >&2
  exit 1
}

awk -F, -v hot="$hot" -v cold="$cold" -v b="$batch" -v c="$cycle" -v n="$cycles" -v total="$total" -v run="$run" '
  /^Run Time/ { v = $0; sub(/.*real /, "", v); sub(/ .*/, "", v); v *= 1000
    # Within a cycle: c inserts, then the flush (INSERT, DELETE = 2 lines).
    i++; pos = (i - 1) % (c + 2)
    if (pos < c) ack[++a] = v; else fl[int((i - 1) / (c + 2)) + 1] += v }
  $1 == "flush_begin" { pb = $2 } $1 == "flush_end" { puts += $2 - pb }
  $1 == "rows" { ok = ($2 == total && $3 == 0) ? "true" : "false" }
  $1 == "files" { files = $2; mb = $3 / 1e6 }
  END {
    asort(ack); m = asort(fl)
    printf "%s\t%d\t%d\t%d\t%.0f\t%.0f\t%.0f\t%.0f\t%.1f\t%d\t%s\t%s\t%s\t%.1f\n", hot, b, c, n,
      ack[int((a - 1) * 0.5) + 1], ack[int((a - 1) * 0.99) + 1], fl[int((m - 1) * 0.5) + 1], fl[m], puts / n, files, ok, run, cold, mb
  }' "$out/tiered.out"
