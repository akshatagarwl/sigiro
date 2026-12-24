#!/usr/bin/env bash
# Measures telemetry sources (SIGIRO_SOURCES): starts `sigiro serve`
# with a TCP syslog receiver on loopback, streams N syslog lines over one
# connection, and reports how long until all are stored (records/s) and the
# resident memory of sigiro idle and after the load.
#
# Pass another sigiro binary (such as a release from before telemetry
# sources) as the second argument to also report its idle memory, for
# comparison.
#
# Usage: scripts/bench-sources.sh path/to/sigiro [path/to/plain-sigiro] [lines] [base-port]
set -euo pipefail
bin=${1:?usage: bench-sources.sh path/to/sigiro [plain-sigiro] [lines] [base-port]}
plain=${2:-}
lines=${3:-200000}
base=${4:-39940}
syslog_port=$((base + 3))
dir=$(mktemp -d)
chmod 700 "$dir"
export SIGIRO_DATA_DIR="$dir/data" SIGIRO_HTTP_PORT=$base SIGIRO_GRPC_PORT=$((base + 1)) \
  SIGIRO_OTLP_HTTP_PORT=$((base + 2)) SIGIRO_HOST_METRICS=off SIGIRO_AGENT_LOGS=off NO_COLOR=1
pid=
trap '[ -n "$pid" ] && kill -KILL $pid 2>/dev/null; rm -rf "$dir"' EXIT
fail() { echo "FAIL: $*"; tail -20 "$dir/serve.log"; exit 1; }
rss_mb() { ps -o rss= -p "$1" | awk '{printf "%.0f", $1 / 1024}'; }

serve() {
  "$1" serve > "$dir/serve.log" 2>&1 &
  pid=$!
  for _ in $(seq 120); do
    curl -sf "localhost:$base/health" > /dev/null && break
    kill -0 $pid 2>/dev/null || fail "serve exited"
    sleep 0.5
  done
  curl -sf "localhost:$base/health" > /dev/null || fail "serve did not start"
  sleep 5
}
stop() {
  kill -TERM $pid
  wait $pid || true
  pid=
  rm -rf "$SIGIRO_DATA_DIR"
}

if [ -n "$plain" ]; then
  serve "$plain"
  echo "plain sigiro idle RSS: $(rss_mb $pid) MB"
  stop
fi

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
                tcp:
                  listening_addr: "127.0.0.1:$syslog_port"
          store:
            type: urn:sigiro:exporter:store
            config:
              project: default
        connections:
          - from: syslog
            to: store
EOF
chmod 600 "$dir/sources.yaml"
export SIGIRO_SOURCES="$dir/sources.yaml"

awk -v n="$lines" 'BEGIN {
  for (i = 1; i <= n; i++)
    printf "<14>1 2026-12-21T10:00:00.%06dZ bench sources-bench %d ID%d - request %d took %d ms status=200 path=/api/v1/items/%d\n", i % 1000000, 1000 + i % 50, i % 7, i, i % 997, i % 1000
}' > "$dir/lines.txt"

serve "$bin"
echo "sources sigiro idle RSS: $(rss_mb $pid) MB"

count() {
  curl -sf "localhost:$base/v1/query" --data-binary \
    "SELECT count(*) AS n FROM sigiro_logs WHERE log_attributes->>'syslog.app_name' = 'sources-bench'" | jq '.[0].n'
}
start=$(date +%s.%N)
nc -N 127.0.0.1 $syslog_port < "$dir/lines.txt" 2>/dev/null || nc 127.0.0.1 $syslog_port < "$dir/lines.txt"
sent=$(date +%s.%N)
peak=0
stored=0
for _ in $(seq 600); do
  peak=$(( $(rss_mb $pid) > peak ? $(rss_mb $pid) : peak ))
  stored=$(count)
  [ "$stored" -ge "$lines" ] && break
  sleep 0.5
done
done_at=$(date +%s.%N)
[ "$stored" -eq "$lines" ] || fail "stored $stored of $lines lines"
awk -v a="$start" -v b="$sent" -v c="$done_at" -v n="$lines" 'BEGIN {
  printf "sent %d lines in %.1fs; all stored after %.1fs: %.0f records/s\n", n, b - a, c - a, n / (c - a)
}'
echo "sources sigiro peak RSS under load: $peak MB, after: $(rss_mb $pid) MB"
stop
