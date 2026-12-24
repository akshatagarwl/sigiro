#!/usr/bin/env bash
# Runs `sigiro serve` against good and bad SIGIRO_SOURCES configurations and
# checks what sigiro-guard lets through:
#
#   refused at startup, by reason (`refused (<reason>)` in the error):
#     a config writable by group or others, a symlink, one in a directory
#     others can write, one owned by another user (when not run as root),
#     a receiver on 0.0.0.0, an exporter other than sigiro's, an extension,
#     and a store node with an unknown key or max_in_flight 0;
#   a good config (syslog on loopback UDP): every line is stored, the
#     listener check finds the receiver, the engine's admin HTTP server is not
#     listening, and SIGTERM stops sigiro within 15 seconds;
#   on Linux, with a debug build: a receiver on 0.0.0.0 that skips the config
#     check is found by the listener check, which stops sigiro. Elsewhere this
#     case is skipped: on macOS a wildcard bind can raise the firewall prompt.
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
  SIGIRO_OTLP_HTTP_PORT=$((base + 2)) SIGIRO_HOST_METRICS=off SIGIRO_AGENT_LOGS=off NO_COLOR=1
pid=
trap '[ -n "$pid" ] && kill -KILL $pid 2>/dev/null; rm -rf "$dir"' EXIT
fail() { echo "FAIL: $*"; tail -20 "$dir/serve.log"; exit 1; }

# config <file> [receiver-address] [store-config] [extra-nodes] [engine]
config() {
  cat > "$1" <<EOF
version: otel_dataflow/v1
engine: ${5:-{\}}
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
                  listening_addr: "${2:-127.0.0.1:$syslog_port}"
          store:
            type: urn:sigiro:exporter:store
            config: ${3:-{ project: default \}}
${4:-}
        connections:
          - from: syslog
            to: store
EOF
  chmod 600 "$1"
}

# refused <case> <config> <expected text>: serve must exit with that text.
refused() {
  SIGIRO_SOURCES="$2" "$bin" serve > "$dir/serve.log" 2>&1 &
  pid=$!
  for _ in $(seq 40); do kill -0 $pid 2>/dev/null || break; sleep 0.5; done
  kill -0 $pid 2>/dev/null && fail "$1: serve kept running"
  if wait $pid; then pid=; fail "$1: serve exited 0"; fi
  pid=
  grep -qF "$3" "$dir/serve.log" || fail "$1: expected \"$3\""
  if "$bin" sources check "$2" > "$dir/check.log" 2>&1; then fail "$1: sources check accepted it"; fi
  grep -qF "$3" "$dir/check.log" || fail "$1: sources check did not say \"$3\""
  echo "ok: refused $1 (serve and sources check)"
}

config "$dir/writable.yaml" && chmod 620 "$dir/writable.yaml"
refused "a group-writable config" "$dir/writable.yaml" "refused (writable-by-others)"
config "$dir/target.yaml" && ln -s "$dir/target.yaml" "$dir/link.yaml"
refused "a symlinked config" "$dir/link.yaml" "refused (symlink)"
mkdir "$dir/shared" && chmod 777 "$dir/shared" && config "$dir/shared/sources.yaml"
refused "a config in a directory others can write" "$dir/shared/sources.yaml" "refused (writable-by-others)"
if [ "$(id -u)" != 0 ]; then
  refused "a config owned by another user" /etc/passwd "refused (not-owner)"
fi
config "$dir/wide.yaml" "0.0.0.0:$syslog_port"
refused "a receiver on every interface" "$dir/wide.yaml" "refused (not-local)"
config "$dir/exporter.yaml" "" "" "          elsewhere:
            type: exporter:otlp_http
            config: { endpoint: \"https://collector.example.com:4318\" }"
refused "a third-party exporter" "$dir/exporter.yaml" "refused (exporter-not-allowed)"
config "$dir/extension.yaml" "" "" "" "{ controller: { extensions: { opamp: { type: \"urn:otel:extension:opamp\", config: { endpoint: \"ws://127.0.0.1:4320/v1/opamp\" } } } } }"
refused "an OpAMP extension" "$dir/extension.yaml" "refused (extension-not-allowed)"
config "$dir/typo.yaml" "" "{ projetc: default }"
refused "a misspelled store key" "$dir/typo.yaml" "unknown field \`projetc\`"
config "$dir/zero.yaml" "" "{ max_in_flight: 0 }"
refused "max_in_flight 0" "$dir/zero.yaml" "max_in_flight must be at least 1"
config "$dir/option.yaml" && sed -i.bak 's/listening_addr/listen_address/' "$dir/option.yaml" &&
  chmod 600 "$dir/option.yaml"
refused "a misspelled receiver option" "$dir/option.yaml" "unknown field \`listen_address\`"

config "$dir/sources.yaml"
"$bin" sources check "$dir/sources.yaml" | grep -qF "default/syslog" || fail "sources check refused a good config"
echo "ok: sources check accepted the good config"
SIGIRO_SOURCES="$dir/sources.yaml" "$bin" serve > "$dir/serve.log" 2>&1 &
pid=$!
for _ in $(seq 60); do
  curl -sf "localhost:$base/health" > /dev/null && break
  kill -0 $pid 2>/dev/null || fail "serve exited"
  sleep 0.5
done
curl -sf "localhost:$base/health" > /dev/null || fail "serve did not start"

for _ in $(seq 20); do
  grep -qF "telemetry sources listen on: [udp 127.0.0.1:$syslog_port]" "$dir/serve.log" && break
  sleep 0.5
done
grep -qF "telemetry sources listen on: [udp 127.0.0.1:$syslog_port]" "$dir/serve.log" ||
  fail "the listener check did not find the syslog receiver"
echo "ok: the listener check found udp 127.0.0.1:$syslog_port"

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

if [ "$(uname -s)" != Linux ]; then
  echo "skip: listener check refusing a wide listener (Linux only: on macOS a wildcard bind can raise the firewall prompt)"
  exit 0
fi
config "$dir/wide-unchecked.yaml" "0.0.0.0:$syslog_port"
SIGIRO_DEBUG_UNCHECKED_SOURCE_ADDRESSES=on SIGIRO_SOURCES="$dir/wide-unchecked.yaml" \
  "$bin" serve > "$dir/serve.log" 2>&1 &
pid=$!
for _ in $(seq 40); do kill -0 $pid 2>/dev/null || break; sleep 0.5; done
kill -0 $pid 2>/dev/null && fail "the listener check did not stop sigiro within 20s"
if wait $pid; then pid=; fail "serve exited 0 with a wide listener"; fi
pid=
if grep -qF "refused (not-local): receiver" "$dir/serve.log"; then
  echo "skip: listener check refusing a wide listener (release build: the config check refused it first)"
  exit 0
fi
grep -qF "refused (not-local): listener udp 0.0.0.0:$syslog_port" "$dir/serve.log" ||
  fail "expected the listener check to refuse udp 0.0.0.0:$syslog_port"
echo "ok: the listener check stopped sigiro for udp 0.0.0.0:$syslog_port"
