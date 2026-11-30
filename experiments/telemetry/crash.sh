#!/usr/bin/env bash
# Kill a writer with SIGKILL mid-ingest and check that every acknowledged
# commit survives. A commit counts as acknowledged once the CLI has printed its
# `Run Time` line (stdout is line-buffered, so the count can only lag).
#
#   ./crash.sh DESIGN [SECONDS]
#
# Prints: design acked_rows recovered_rows lost reopen_ms
set -euo pipefail
source "$(dirname "$0")/common.sh"
design=$1 secs=${2:-4}
run=crash-$design-$(date +%s)-$$
out=${TEL_OUT:-$HOME/.cache/tel-out}/$run
mkdir -p "$out"

{
  attach "$design" "$run"
  echo "CREATE TABLE IF NOT EXISTS db.spans AS $(spans 0 0 1);"
  echo ".timer on"
  for ((c = 0; c < 2000; c++)); do
    echo "INSERT INTO db.spans $(spans $((c * 1000)) 1000 1000);"
  done
} >"$out/crash.sql"

stdbuf -oL "$duckdb" -no-agent <"$out/crash.sql" >"$out/crash.out" 2>"$out/crash.err" &
pid=$!
sleep "$secs"
kill -9 "$pid"
wait "$pid" 2>/dev/null || true
# The first Run Time line is the CREATE TABLE.
acked=$(($(grep -c '^Run Time' "$out/crash.out") - 1))
acked=$((acked < 0 ? 0 : acked * 1000))

start=$(date +%s%N)
recovered=$({
  attach "$design" "$run"
  echo "SELECT count(*) FROM db.spans;"
} | "$duckdb" -no-agent -csv -noheader 2>"$out/recover.err" | tail -n 1 | tr -d '\r')
end=$(date +%s%N)
recovered=${recovered:-ERROR}
lost=NA
[[ $recovered =~ ^[0-9]+$ ]] && lost=$((recovered >= acked ? 0 : acked - recovered))
printf '%s\t%s\t%s\t%s\t%d\n' "$design" "$acked" "$recovered" "$lost" $(((end - start) / 1000000))
