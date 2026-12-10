#!/usr/bin/env bash
# Replay one OTLP/JSON cassette (scripts/replay-cassette.sh) into two sigiro
# binaries, each on a fresh data dir, and compare what they stored. Passing the
# same binary twice checks that ingest is deterministic; passing two builds
# shows every stored row a change altered.
#
# Usage: scripts/replay-diff.sh <cassette.jsonl> <sigiro-a> <sigiro-b> [out-dir] [base-port]
#
# Faults, applied to side b only so that side a is the clean reference:
#   REPLAY_KILL_AT="40 80"  SIGKILL the server right after it acknowledges these
#                           requests (1-based), restart it on the same data dir
#                           and send the rest. Acknowledged data must survive.
#   REPLAY_RESEND=1         after each restart, send the last acknowledged request
#                           again, as a client that never saw the reply would.
#   REPLAY_FAILPOINTS=...   FAILPOINTS for a binary built with `--features
#                           failpoints` (src/failpoint.rs), to fail inside a
#                           commit, for example
#                           'ingest.after_commit=3*off->return(kill)'. A request
#                           that fails is sent again, after a restart if the
#                           server died, as an OTLP client retries.
#   REPLAY_RETRY_REENCODE=1 send those retries as the same JSON with different
#                           whitespace. sigiro recognises a retry by its bytes,
#                           so this is expected to store rows twice; it shows
#                           the diff catches a lost or duplicated request.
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

pid=
trap '[ -z "$pid" ] || kill -9 "$pid" 2>/dev/null || true' EXIT

# Start the binary on the side's data dir and wait until it is healthy.
start() {
  local label=$1 bin=$2 dir="$out/$1"
  FAILPOINTS=$([ "$label" = b ] && echo "${REPLAY_FAILPOINTS:-}") \
  SIGIRO_DATA_DIR="$dir/data" SIGIRO_HTTP_PORT=$base SIGIRO_GRPC_PORT=$((base + 1)) \
    SIGIRO_OTLP_HTTP_PORT=$((base + 2)) SIGIRO_AGENT_LOGS=off NO_COLOR=1 \
    "$bin" serve >> "$dir/serve.log" 2>&1 &
  pid=$!
  for _ in $(seq 120); do
    curl -sf "localhost:$base/health" > /dev/null && return
    kill -0 $pid 2>/dev/null || { echo "FAIL: $label exited"; tail -20 "$dir/serve.log"; exit 2; }
    sleep 0.5
  done
  echo "FAIL: $label did not become healthy"; exit 2
}

restarts=0
retries=0
send() {
  local label=$1 bin=$2 line=$3 dir="$out/$1" code compact=-c
  for _ in $(seq 20); do
    code=$(jq $compact .body <<< "$line" | curl -s -o "$dir/last-response" -w '%{http_code}' \
      "localhost:$((base + 2))$(jq -r .path <<< "$line")" -H 'content-type: application/json' --data-binary @- || true)
    [ "$code" = 200 ] && return
    [ -n "${REPLAY_FAILPOINTS:-}" ] && [ "$label" = b ] || break
    retries=$((retries + 1))
    [ -z "${REPLAY_RETRY_REENCODE:-}" ] || compact=--tab
    if ! kill -0 $pid 2>/dev/null; then
      wait $pid 2>/dev/null || true
      restarts=$((restarts + 1))
      start "$label" "$bin"
    fi
  done
  echo "FAIL: $label ingest returned $code: $(cat "$dir/last-response" 2>/dev/null)"; exit 2
}

# Start one binary, send the cassette in order (with the side's faults), wait
# until the stored row count stops changing, dump every table in a total
# order, stop the binary.
run() {
  local label=$1 bin=$2 kills=" $3 " dir="$out/$1" last=-1 same=0 now t line n=0
  rm -rf "$dir" && mkdir -p "$dir"
  start "$label" "$bin"
  while IFS= read -r line; do
    n=$((n + 1))
    send "$label" "$bin" "$line"
    case "$kills" in *" $n "*)
      kill -9 $pid && { wait $pid 2>/dev/null || true; }
      start "$label" "$bin"
      [ -z "${REPLAY_RESEND:-}" ] || send "$label" "$bin" "$line"
      echo "$label: killed after request $n and restarted${REPLAY_RESEND:+, request resent}" ;;
    esac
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
  pid=
  ! grep -qi panic "$dir/serve.log" || { echo "FAIL: $label logged a panic"; exit 2; }
  echo "$label: $("$bin" --version) stored $now rows, $retries requests resent, $restarts restarts after a crash"
}

run a "$bin_a" ""
run b "$bin_b" "${REPLAY_KILL_AT:-}"

status=0
for t in $tables; do
  ha=$(shasum -a 256 < "$out/a/$t.json" | cut -c1-16)
  hb=$(shasum -a 256 < "$out/b/$t.json" | cut -c1-16)
  if [ "$ha" = "$hb" ]; then echo "same  $t $ha"; else
    echo "DIFF  $t $ha $hb rows a=$(jq length "$out/a/$t.json") b=$(jq length "$out/b/$t.json")"; status=1
  fi
done
echo "dumps: $out"
exit $status
