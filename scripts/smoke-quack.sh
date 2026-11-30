#!/usr/bin/env bash
# Starts `sigiro serve` with the quack query surface on a locked-down local
# data dir, ingests two logs, then checks that a permitted query is served over
# the quack edge (`sigiro query`) and that /v1/query refuses a denied one.
#
# `sigiro query` refuses anything outside its federation subset before sending
# it, so a denied query reaches the quack gate only from a raw quack client;
# `query_policy::tests::a_locked_project_still_serves_quack` covers that case.
#
# Usage: scripts/smoke-quack.sh path/to/sigiro [base-port]
set -euo pipefail
bin=${1:?usage: smoke-quack.sh path/to/sigiro [base-port]}
base=${2:-39910}
dir=$(mktemp -d)
export SIGIRO_DATA_DIR="$dir/data" SIGIRO_HTTP_PORT=$base SIGIRO_GRPC_PORT=$((base + 1)) \
  SIGIRO_OTLP_HTTP_PORT=$((base + 2)) SIGIRO_QUERY_SURFACE=quack SIGIRO_QUACK_PORT=$((base + 3)) \
  SIGIRO_QUACK_TOKEN=smoke-token NO_COLOR=1
"$bin" serve > "$dir/serve.log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null; wait $pid 2>/dev/null; rm -rf "$dir"' EXIT
fail() { echo "FAIL: $*"; tail -20 "$dir/serve.log"; exit 1; }

for _ in $(seq 60); do
  curl -sf "localhost:$base/health" > /dev/null && break
  kill -0 $pid 2>/dev/null || fail "serve exited"
  sleep 0.5
done
curl -sf "localhost:$base/health" > /dev/null || fail "serve did not start"

now="$(date +%s)000000000"
log='{"timeUnixNano":"'$now'","severityNumber":9,"body":{"stringValue":"ok"}}'
code=$(curl -s -o /dev/null -w '%{http_code}' "localhost:$((base + 2))/v1/logs" \
  -H 'content-type: application/json' \
  -d '{"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"smoke"}}]},"scopeLogs":[{"logRecords":['"$log,$log"']}]}]}')
[ "$code" = 200 ] || fail "ingest returned $code"
sleep 3

served=$(SIGIRO_EDGES="local=127.0.0.1:$((base + 3))" RUST_LOG=warn \
  "$bin" query --full-scan "SELECT count(*) AS n FROM sigiro_logs") || fail "sigiro query: $served"
echo "$served" | grep -q '"n": 2' || fail "permitted quack query returned: $served"
echo "ok: quack edge served the permitted query"

code=$(curl -s -o "$dir/out" -w '%{http_code}' "localhost:$base/v1/query" \
  --data-binary "SELECT getenv('HOME')")
[ "$code" = 400 ] || fail "denied /v1/query returned $code: $(cat "$dir/out")"
echo "ok: /v1/query refused the denied query"

! grep -qi panic "$dir/serve.log" || fail "serve logged a panic"
