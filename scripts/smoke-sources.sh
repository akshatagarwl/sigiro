#!/usr/bin/env bash
# Starts `sigiro serve` (built with `--features sources`) with a syslog
# receiver on loopback UDP, sends it syslog lines, and checks that:
#   1. every line is stored in sigiro_logs,
#   2. the engine's admin HTTP server is not listening,
#   3. a group-writable SIGIRO_SOURCES file is refused at startup,
#   4. SIGTERM stops the pipelines and sigiro within 15 seconds.
#
# Usage: scripts/smoke-sources.sh path/to/sigiro [base-port] [lines]
set -euo pipefail
bin=${1:?usage: smoke-sources.sh path/to/sigiro [base-port] [lines]}
base=${2:-39920}
lines=${3:-5}
syslog_port=$((base + 3))
dir=$(mktemp -d)
chmod 700 "$dir"
export SIGIRO_DATA_DIR="$dir/data" SIGIRO_HTTP_PORT=$base SIGIRO_GRPC_PORT=$((base + 1)) \
  SIGIRO_OTLP_HTTP_PORT=$((base + 2)) SIGIRO_HOST_METRICS=off SIGIRO_AGENT_LOGS=off \
  SIGIRO_SOURCES="$dir/sources.yaml" NO_COLOR=1
pid=
trap '[ -n "$pid" ] && kill -KILL $pid 2>/dev/null; rm -rf "$dir"' EXIT
fail() { echo "FAIL: $*"; tail -20 "$dir/serve.log"; exit 1; }

cat > "$dir/sources.yaml" <<EOF
version: otel_dataflow/v1
engine: {}
policies:
  resources:
    core_allocation:
      type: core_count
      count: 1
groups:
  default:
    pipelines:
      syslog:
        nodes:
          syslog:
            type: receiver:syslog_cef
            config:
              protocol:
                udp:
                  listening_addr: "127.0.0.1:$syslog_port"
          store:
            type: urn:sigiro:exporter:store
            config:
              project: default
        connections:
          - from: syslog
            to: store
EOF

chmod 620 "$dir/sources.yaml"
if "$bin" serve > "$dir/serve.log" 2>&1; then fail "serve accepted a group-writable SIGIRO_SOURCES"; fi
grep -q 'must not be writable by group or others' "$dir/serve.log" || fail "wrong refusal"
echo "ok: group-writable config refused"
chmod 600 "$dir/sources.yaml"

"$bin" serve > "$dir/serve.log" 2>&1 &
pid=$!
for _ in $(seq 60); do
  curl -sf "localhost:$base/health" > /dev/null && break
  kill -0 $pid 2>/dev/null || fail "serve exited"
  sleep 0.5
done
curl -sf "localhost:$base/health" > /dev/null || fail "serve did not start"
sleep 2

if lsof -nP -a -p $pid -iTCP -sTCP:LISTEN | grep -q ':8080 '; then fail "engine admin server is listening"; fi
echo "ok: no engine admin server"

start=$(date +%s)
for i in $(seq "$lines"); do
  printf '<14>1 2026-12-21T10:00:00Z smoke sources-smoke 1 ID%d - smoke line %d\n' "$i" "$i"
done | while IFS= read -r line; do printf '%s' "$line" | nc -u -w0 127.0.0.1 $syslog_port; done

query() { curl -sf "localhost:$base/v1/query" --data-binary "$1"; }
stored=0
for _ in $(seq 60); do
  stored=$(query "SELECT count(*) AS n FROM sigiro_logs WHERE log_attributes->>'syslog.app_name' = 'sources-smoke'" | jq '.[0].n')
  [ "$stored" -ge "$lines" ] && break
  sleep 0.5
done
[ "$stored" -eq "$lines" ] || fail "stored $stored of $lines lines"
echo "ok: stored $stored of $lines lines in $(( $(date +%s) - start ))s"

kill -TERM $pid
for _ in $(seq 30); do kill -0 $pid 2>/dev/null || break; sleep 0.5; done
kill -0 $pid 2>/dev/null && fail "serve did not stop within 15s of SIGTERM"
wait $pid || fail "serve exited non-zero after SIGTERM"
pid=
echo "ok: stopped cleanly"
