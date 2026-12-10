#!/usr/bin/env bash
# Replay one OTLP/JSON cassette (scripts/replay-cassette.sh) into two sigiro
# binaries, each on a fresh data dir, and compare what they stored. Passing the
# same binary twice checks that ingest is deterministic; passing two builds
# shows every stored row a change altered.
#
# Usage: scripts/replay-diff.sh <cassette.jsonl> <sigiro-a> <sigiro-b> [out-dir] [base-port]
# Exit 0 when every table is identical, 1 when any differs. Dumps stay in out-dir.
set -euo pipefail
cassette=${1:?usage: replay-diff.sh <cassette.jsonl> <sigiro-a> <sigiro-b> [out-dir] [base-port]}
bin_a=${2:?missing sigiro-a}
bin_b=${3:?missing sigiro-b}
out=${4:-$(mktemp -d)}
base=${5:-39950}
tables="sigiro_spans sigiro_logs sigiro_metrics_gauge sigiro_metrics_sum sigiro_metrics_histogram sigiro_metrics_exp_histogram"
mkdir -p "$out"
[ -s "$cassette" ] || { echo "FAIL: $cassette is empty"; exit 2; }

query() { curl -s "localhost:$base/v1/query" --data-binary "$1"; }
total() {
  local n=0 t c
  for t in $tables; do
    c=$(query "SELECT count(*) AS n FROM $t" | jq -r '.. | .n? // empty' | head -1)
    n=$((n + ${c:-0}))
  done
  echo "$n"
}

# Start one binary, send the cassette in order, wait until the stored row count
# stops changing, dump every table in a total order, stop the binary.
run() {
  local label=$1 bin=$2 dir="$out/$1" pid last=-1 same=0 now t line
  rm -rf "$dir" && mkdir -p "$dir"
  SIGIRO_DATA_DIR="$dir/data" SIGIRO_HTTP_PORT=$base SIGIRO_GRPC_PORT=$((base + 1)) \
    SIGIRO_OTLP_HTTP_PORT=$((base + 2)) SIGIRO_AGENT_LOGS=off NO_COLOR=1 \
    "$bin" serve > "$dir/serve.log" 2>&1 &
  pid=$!
  trap "kill $pid 2>/dev/null || true" EXIT
  for _ in $(seq 60); do
    curl -sf "localhost:$base/health" > /dev/null && break
    kill -0 $pid 2>/dev/null || { echo "FAIL: $label exited"; tail -20 "$dir/serve.log"; exit 2; }
    sleep 0.5
  done
  while IFS= read -r line; do
    code=$(jq -c .body <<< "$line" | curl -s -o "$dir/last-response" -w '%{http_code}' \
      "localhost:$((base + 2))$(jq -r .path <<< "$line")" -H 'content-type: application/json' --data-binary @-)
    [ "$code" = 200 ] || { echo "FAIL: $label ingest returned $code: $(cat "$dir/last-response")"; exit 2; }
  done < "$cassette"
  for _ in $(seq 60); do
    now=$(total)
    if [ "$now" = "$last" ] && [ "$now" != 0 ]; then same=$((same + 1)); else same=0; fi
    [ "$same" -ge 3 ] && break
    last=$now
    sleep 1
  done
  for t in $tables; do
    query "SELECT * FROM $t ORDER BY ALL" > "$dir/$t.json"
  done
  kill $pid 2>/dev/null || true
  wait $pid 2>/dev/null || true
  trap - EXIT
  ! grep -qi panic "$dir/serve.log" || { echo "FAIL: $label logged a panic"; exit 2; }
  echo "$label: $("$bin" --version) stored $now rows"
}

run a "$bin_a"
run b "$bin_b"

status=0
for t in $tables; do
  ha=$(shasum -a 256 < "$out/a/$t.json" | cut -c1-16)
  hb=$(shasum -a 256 < "$out/b/$t.json" | cut -c1-16)
  if [ "$ha" = "$hb" ]; then echo "same  $t $ha"; else echo "DIFF  $t $ha $hb"; status=1; fi
done
echo "dumps: $out"
exit $status
