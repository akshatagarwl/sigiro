#!/usr/bin/env bash
# Replay one OTLP/JSON cassette (scripts/replay-cassette.sh) into two sigiro
# binaries, each on a fresh data dir, and compare what they stored. Passing the
# same binary twice checks that ingest is deterministic; passing two builds
# shows every stored row a change altered.
#
# Usage: scripts/replay-diff.sh <cassette.jsonl> <sigiro-a> <sigiro-b> [out-dir] [base-port]
#
# Side a is always the clean reference: one client, no faults. These apply to
# side b only:
#   REPLAY_CLIENTS=8        send from this many clients at once. Request n goes
#                           to client n mod clients, so the split is fixed but
#                           the arrival order is not.
#   REPLAY_KILL_AT="40 80"  SIGKILL the server right after it acknowledges these
#                           requests (1-based). Acknowledged data must survive.
#   REPLAY_RESEND=1         send each of those requests again after the restart,
#                           as a client that never saw the reply would.
#   REPLAY_PAUSE_AT="40 80" after these requests, stop sending for
#                           REPLAY_PAUSE_SECS (default 2), so writers go idle.
#   REPLAY_FAILPOINTS=...   FAILPOINTS for a binary built with `--features
#                           failpoints` (src/failpoint.rs), for example
#                           'ingest.after_commit=3*off->return(kill)'.
#   REPLAY_RETRY_REENCODE=1 send retries as the same JSON with different
#                           whitespace. sigiro recognises a retry by its bytes,
#                           so this is expected to store rows twice; it shows
#                           the diff catches a lost or duplicated request.
#
# A server that dies is started again on the same data dir, and a request that
# fails is sent again until it succeeds, as an OTLP client retries. Before the
# tables are dumped the server is restarted without failure points, so the dump
# is what a clean start reads from disk.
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

supervisor=
stop_server() {
  [ -n "$supervisor" ] || return 0
  touch "$dir/stop"
  until [ -e "$dir/stopped" ]; do
    kill -9 "$(cat "$dir/pid" 2>/dev/null)" 2>/dev/null || true
    sleep 0.1
  done
  wait "$supervisor" 2>/dev/null || true
  supervisor=
}
trap 'stop_server; kill $(jobs -p) 2>/dev/null || true' EXIT

healthy() { curl -sf "localhost:$base/health" > /dev/null; }
wait_healthy() {
  for _ in $(seq 240); do
    healthy && return
    sleep 0.25
  done
  echo "FAIL: server did not become healthy"; tail -20 "$dir/serve.log"; exit 2
}

# Run the binary on $dir/data and start it again whenever it dies, until
# $dir/stop exists. Each start appends a line to $dir/starts.
start_server() {
  local bin=$1 failpoints=$2
  rm -f "$dir/stop" "$dir/stopped"
  (
    trap 'kill -9 "$(cat "$dir/pid" 2>/dev/null)" 2>/dev/null' TERM
    while [ ! -e "$dir/stop" ]; do
      echo start >> "$dir/starts"
      FAILPOINTS=$failpoints SIGIRO_DATA_DIR="$dir/data" SIGIRO_HTTP_PORT=$base \
        SIGIRO_GRPC_PORT=$((base + 1)) SIGIRO_OTLP_HTTP_PORT=$((base + 2)) \
        SIGIRO_AGENT_LOGS=off NO_COLOR=1 "$bin" serve >> "$dir/serve.log" 2>&1 &
      echo $! > "$dir/pid"
      wait $! 2>/dev/null || true
    done
    touch "$dir/stopped"
  ) &
  supervisor=$!
  wait_healthy
}

# Send request $1 (a cassette line) until the server acknowledges it.
send() {
  local line=$1 code compact=-c path
  path=$(jq -r .path <<< "$line")
  for _ in $(seq 400); do
    code=$(jq $compact .body <<< "$line" | curl -s -o /dev/null -w '%{http_code}' --max-time 30 \
      "localhost:$((base + 2))$path" -H 'content-type: application/json' --data-binary @- || true)
    [ "$code" = 200 ] && return
    echo "$code" >> "$dir/retries"
    [ -z "${REPLAY_RETRY_REENCODE:-}" ] || compact=--tab
    sleep 0.1
  done
  echo "FAIL: request never acknowledged, last status $code" >> "$dir/failed"
  return 1
}

# One client: send every request whose number is $1 mod $2, in order.
client() {
  local me=$1 clients=$2 kills=" $3 " pauses=" $4 " n=0 line
  while IFS= read -r line; do
    n=$((n + 1))
    [ $((n % clients)) = "$me" ] || continue
    send "$line" || return 1
    case "$kills" in *" $n "*)
      kill -9 "$(cat "$dir/pid")" 2>/dev/null || true
      echo "$n" >> "$dir/kills"
      sleep 0.5
      wait_healthy
      [ -z "${REPLAY_RESEND:-}" ] || send "$line" || return 1 ;;
    esac
    case "$pauses" in *" $n "*) sleep "${REPLAY_PAUSE_SECS:-2}" ;; esac
  done < "$cassette"
}

query() { curl -s "localhost:$base/v1/query" --data-binary "$1"; }
total() {
  local n=0 t c
  for t in $tables; do
    c=$(query "SELECT count(*) AS n FROM $t" | jq -r '.. | .n? // empty' | head -1)
    n=$((n + ${c:-0}))
  done
  echo "$n"
}
lines() { [ -e "$1" ] && wc -l < "$1" | tr -d ' ' || echo 0; }

# Replay the cassette into one binary with the side's faults, then restart it
# clean and dump every table in a total order.
run() {
  local label=$1 bin=$2 clients=$3 failpoints=$4 kills=$5 pauses=$6 last=-1 same=0 now t c pids=""
  dir="$out/$label"
  rm -rf "$dir" && mkdir -p "$dir"
  start_server "$bin" "$failpoints"
  for c in $(seq 0 $((clients - 1))); do
    client "$c" "$clients" "$kills" "$pauses" &
    pids="$pids $!"
  done
  for c in $pids; do wait "$c" || true; done
  [ ! -e "$dir/failed" ] || { echo "FAIL: $label: $(head -1 "$dir/failed")"; tail -20 "$dir/serve.log"; exit 2; }
  stop_server
  local crashes=$(($(lines "$dir/starts") - 1))
  start_server "$bin" ""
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
  stop_server
  echo "$label: $("$bin" --version) stored $now rows; $clients clients, $(lines "$dir/retries") requests resent, $crashes restarts after the server died, $(grep -ci panic "$dir/serve.log" || true) panic lines"
}

run a "$bin_a" 1 "" "" ""
run b "$bin_b" "${REPLAY_CLIENTS:-1}" "${REPLAY_FAILPOINTS:-}" "${REPLAY_KILL_AT:-}" "${REPLAY_PAUSE_AT:-}"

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
