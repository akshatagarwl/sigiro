#!/usr/bin/env bash
# Print the smallest DuckDB memory_limit (of 128MB..16GB, about 1.4x apart) at
# which a query succeeds, and its last output line. Used to find where a
# query's memory goes.
#   scripts/duckdb-min-memory.sh "<setup SQL>" "<query>"
set -uo pipefail
for mem in 128MB 192MB 256MB 384MB 512MB 768MB 1GB 1536MB 2GB 3GB 4GB 6GB 8GB 12GB 16GB; do
  # No spilling to disk: results then depend only on the query, not on the
  # working directory, and match a reader with file access turned off.
  out=$(duckdb -no-agent -batch -csv -c "$1; SET threads = 2; SET memory_limit = '$mem'; SET temp_directory = ''; SET preserve_insertion_order = false; $2" 2>&1)
  if grep -qE 'Out of Memory|allocate' <<<"$out"; then continue; fi
  echo "$mem -> $(tail -1 <<<"$out")"; exit 0
done
echo ">16GB"
