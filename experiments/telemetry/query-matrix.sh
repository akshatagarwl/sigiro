#!/usr/bin/env bash
# Build one 10M-span hour per layout, then run query.sh on each, REPS times,
# into $TEL_OUT/query.tsv (ingest lines go to build.tsv). Needs env.sh.
#
# Layouts:
#   lake-1s       DuckLake, Postgres catalog, S3: a 10k-span commit per second
#   lake-1s-compacted   the same after DuckLake merges adjacent files
#   lake-flush    DuckLake on S3 written in 1M-span files (a buffered flush)
#   objfs         duckdb_object_storage on S3, 100k-span commits
#   lake-local    DuckLake with a local catalog and files (sigiro local mode)
#   native        one local DuckDB file (a hot tier on the node)
set -euo pipefail
cd "$(dirname "$0")"
source ./common.sh
out=${TEL_OUT:-$HOME/.cache/tel-out}
mkdir -p "$out"
reps=${REPS:-3}
./latency.sh "${LATENCY:-20}" >/dev/null
stamp=$(date +%s)

build() { # label design batch commits
  local run=q-$1-$stamp
  ./ingest.sh "$2" "$3" "$4" "$run" | sed "s/^/$1\t/" >>"$out/build.tsv"
  echo "$run"
}

query() { # label design run
  for _ in $(seq "$reps"); do
    ./query.sh "$2" "$3" "$1" >>"$out/query.tsv"
  done
}

# LAYOUTS picks a subset (lake-1s also gives lake-1s-compacted).
layouts=${LAYOUTS:-lake-1s lake-flush objfs lake-local native}
wants() { [[ " $layouts " == *" $1 "* ]]; }

declare -A runs
wants lake-1s && runs[lake-1s]=$(build lake-1s lake-pg-s3 10000 1000)
wants lake-flush && runs[lake-flush]=$(build lake-flush lake-pg-s3 1000000 10)
wants objfs && runs[objfs]=$(build objfs objfs-s3 100000 100)
wants lake-local && runs[lake-local]=$(build lake-local lake-local 10000 1000)
wants native && runs[native]=$(build native native 1000000 10)

wants lake-1s && query lake-1s lake-pg-s3 "${runs[lake-1s]}"
wants lake-flush && query lake-flush lake-pg-s3 "${runs[lake-flush]}"
wants objfs && query objfs objfs-s3 "${runs[objfs]}"
wants lake-local && query lake-local lake-local "${runs[lake-local]}"
wants native && query native native "${runs[native]}"
wants lake-1s || {
  echo finished
  exit 0
}

# Compact lake-1s the way DuckLake maintenance would, and time it.
run=${runs[lake-1s]}
{
  echo "CALL enable_logging('HTTP', storage = 'memory');"
  attach lake-pg-s3 "$run"
  echo ".timer on"
  echo "CALL ducklake_merge_adjacent_files('db');"
  echo "CALL ducklake_expire_snapshots('db', older_than => now());"
  echo "CALL ducklake_cleanup_old_files('db', cleanup_all => true);"
  echo ".timer off"
  echo ".mode csv"
  echo "SELECT 'http', request.type, count(*) FROM duckdb_logs_parsed('HTTP') GROUP BY ALL;"
  echo "SELECT 'files', count(*) FROM __ducklake_metadata_db.${run//-/_}.ducklake_data_file;"
} >"$out/$run/compact.sql"
"$duckdb" -no-agent <"$out/$run/compact.sql" 2>"$out/$run/compact.err" | tr -d '\r' >"$out/$run/compact.out"
{
  printf 'compact\t'
  grep '^Run Time' "$out/$run/compact.out" | awk '{printf "%s ", $5}'
  grep -E '^(http|files),' "$out/$run/compact.out" | tr '\n' ' '
  echo
} >>"$out/build.tsv"
query lake-1s-compacted lake-pg-s3 "$run"
echo finished
