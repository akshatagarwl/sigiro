#!/usr/bin/env bash
# Does a heavy /v1/query starve ingest? Seeds bulky spans, then runs steady
# Pi-like ingest in two phases: alone ("baseline"), then next to concurrent
# heavy queries ("pressure"). Records every ingest request's HTTP status and
# latency, each query's outcome, and the server's peak RSS.
#
# usage: scripts/soak-query-pressure.sh <sigiro-binary> [phase-seconds] [out-dir]
# env:   PRESSURE_MEMORY_LIMIT (512MB)  per-project DuckDB memory_limit
#        PRESSURE_THREADS (4)           DuckDB threads
#        PRESSURE_SEED_SPANS (400000)   bulky spans seeded before the phases; 0 reuses
#                                       the spans already in out-dir
#        PRESSURE_QUERIES (3)           concurrent heavy-query loops
#        PRESSURE_SEED_RATE (150)       traces/s per seeding worker; faster drops spans
#                                       in telemetrygen's batch queue
#        PRESSURE_SHAPES ("0 1 2 3 4") heavy-query shapes to cycle through
#        PRESSURE_WORKERS (4)           ingest workers
#        PRESSURE_PORT_BASE (39920)
#        PRESSURE_EXTRA_ENV             extra "K=V K=V" for the server
# needs: curl, jq, telemetrygen
set -euo pipefail

binary=$1
phase=${2:-60}
out=${3:-$(mktemp -d /tmp/sigiro-pressure.XXXXXX)}
base=${PRESSURE_PORT_BASE:-39920}
http=$base otlp=$((base + 1)) grpc=$((base + 2))
api=http://127.0.0.1:$http
rm -rf "$out/ingest" "$out/queries" "$out/rss.kb" "$out/stop"
mkdir -p "$out/home" "$out/data" "$out/ingest" "$out/queries"

# shellcheck disable=SC2086
env -i PATH="$PATH" HOME="$out/home" SIGIRO_BIND=127.0.0.1 SIGIRO_AGENT_LOGS=off SIGIRO_HOST_METRICS=off \
  SIGIRO_DUCKDB_MEMORY_LIMIT="${PRESSURE_MEMORY_LIMIT:-512MB}" \
  SIGIRO_DUCKDB_THREADS="${PRESSURE_THREADS:-4}" RUST_LOG=info ${PRESSURE_EXTRA_ENV:-} \
  "$binary" serve --data-dir "$out/data" --http-port "$http" \
  --otlp-http-port "$otlp" --otlp-grpc-port "$grpc" > "$out/server.log" 2>&1 &
server=$!
trap 'kill $(jobs -p) 2>/dev/null || true; wait 2>/dev/null || true' EXIT
for _ in $(seq 1 60); do
  curl -sf "$api/health" > /dev/null && break
  kill -0 "$server" 2> /dev/null || { echo "server exited, see $out/server.log" >&2; exit 1; }
  sleep 1
done
echo "pressure: pid=$server out=$out"

rss_watch() {
  while kill -0 "$server" 2> /dev/null; do
    ps -o rss= -p "$server" >> "$out/rss.kb" || true
    sleep 1
  done
}
rss_watch &

query() {
  curl -s -o "$2" -w '%{http_code} %{time_total}\n' -H 'Content-Type: text/plain' \
    --data "$1" "$api/v1/query"
}

seed=${PRESSURE_SEED_SPANS:-400000}
[ "$seed" -gt 0 ] && echo "seeding $seed bulky spans" && telemetrygen traces --otlp-http --otlp-insecure --otlp-endpoint "127.0.0.1:$otlp" \
  --workers 8 --rate "${PRESSURE_SEED_RATE:-150}" --traces $((seed / 80)) --child-spans 9 --service pressure-seed \
  --telemetry-attributes "payload=\"$(printf 'x%.0s' $(seq 1 1500))\"" \
  > "$out/seed.log" 2>&1
sleep 3
query "SELECT count(*) AS spans FROM sigiro_spans" "$out/seed.count" > /dev/null
echo "seeded: $(cat "$out/seed.count")"

# One Pi-like turn per request: a 3-span trace. Each line: phase code seconds.
worker() {
  local w=$1 i=0 now tid line
  while [ ! -e "$out/stop" ]; do
    i=$((i + 1))
    now=$(date +%s%N)
    tid=$(printf '%08x%08x%016x' "$w" "$i" "$now")
    line=$(curl -s -o /dev/null -w '%{http_code} %{time_total}' -H 'Content-Type: application/json' \
      --data "{\"resourceSpans\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"pi-pressure\"}}]},\"scopeSpans\":[{\"scope\":{\"name\":\"pi\"},\"spans\":[
{\"traceId\":\"$tid\",\"spanId\":\"$(printf '%08x%08x' "$w" "$i")\",\"name\":\"invoke_agent pi\",\"kind\":1,\"startTimeUnixNano\":\"$now\",\"endTimeUnixNano\":\"$((now + 900000000))\"},
{\"traceId\":\"$tid\",\"spanId\":\"$(printf '%08x%08x' "$w" $((i + 1000000000)))\",\"parentSpanId\":\"$(printf '%08x%08x' "$w" "$i")\",\"name\":\"chat claude\",\"kind\":3,\"startTimeUnixNano\":\"$now\",\"endTimeUnixNano\":\"$((now + 700000000))\"},
{\"traceId\":\"$tid\",\"spanId\":\"$(printf '%08x%08x' "$w" $((i + 2000000000)))\",\"parentSpanId\":\"$(printf '%08x%08x' "$w" "$i")\",\"name\":\"execute_tool bash\",\"kind\":1,\"startTimeUnixNano\":\"$((now + 700000000))\",\"endTimeUnixNano\":\"$((now + 850000000))\"}]}]}]}" \
      "http://127.0.0.1:$otlp/v1/traces" || echo "000 0")
    echo "$(cat "$out/phase") $line" >> "$out/ingest/$w"
    sleep 0.2
  done
}

# Heavy shapes, picked by PRESSURE_SHAPES (default all), each line: shape code seconds.
# 0 cpu: a many-to-many join that runs until the query timeout.
# Memory shapes build a ~1.9 KB string per span (sigiro stores big attribute
# values once, so real attribute columns are small):
# 1 memory: one non-spillable string_agg state.
# 2 memory: one non-spillable list() state.
# 3 memory: a full sort (spillable).
# 4 memory: a hash aggregate over distinct strings (spillable).
heavy=(
  "SELECT count(*) FROM sigiro_spans a JOIN sigiro_spans b ON a.span_name = b.span_name AND a.service_name = b.service_name WHERE length(a.span_attributes) > length(b.span_attributes)"
  "SELECT length(string_agg(repeat(span_id || trace_id, 40), ',')) FROM sigiro_spans"
  "SELECT len(list(repeat(span_id || trace_id, 40))) FROM sigiro_spans"
  "SELECT count(*) FROM (SELECT repeat(span_id || trace_id, 40) AS s FROM sigiro_spans ORDER BY s OFFSET 1)"
  "SELECT count(*) FROM (SELECT repeat(span_id || trace_id, 40) AS s, count(*) FROM sigiro_spans GROUP BY s)"
)
read -r -a shapes <<< "${PRESSURE_SHAPES:-0 1 2 3 4}"
query_loop() {
  local q=$1 n=0 shape
  while :; do
    shape=${shapes[$(((q + n) % ${#shapes[@]}))]}
    echo "$shape $(query "${heavy[$shape]}" "$out/queries/last.$q")" >> "$out/queries/$q"
    n=$((n + 1))
  done
}

echo baseline > "$out/phase"
wpids=()
for w in $(seq 1 "${PRESSURE_WORKERS:-4}"); do worker "$w" & wpids+=($!); done
sleep "$phase"
echo pressure > "$out/phase"
qpids=()
for q in $(seq 1 "${PRESSURE_QUERIES:-3}"); do query_loop "$q" & qpids+=($!); done
sleep "$phase"
kill "${qpids[@]}" 2> /dev/null || true
echo recovery > "$out/phase"
sleep "$phase"
# Let each worker finish its request, so stored and accepted cover the same ones.
touch "$out/stop"
wait "${wpids[@]}" 2> /dev/null || true
sleep 3

echo "ingest by phase (requests, non-2xx, p50 s, p99 s, max s):"
cat "$out"/ingest/* | sort -k1,1 -k3,3n | awk '
  { n[$1]++; if ($2 !~ /^2/) bad[$1]++; t[$1, n[$1]] = $3 }
  END { for (p in n) printf "  %-9s %6d %5d %7.3f %7.3f %7.3f\n", p, n[p], bad[p] + 0,
        t[p, int(n[p] * 0.5) + 1], t[p, int(n[p] * 0.99) + 1], t[p, n[p]] }'
echo "ingest status codes:"; awk '{print "  " $1, $2}' "$out"/ingest/* | sort | uniq -c
echo "heavy queries (shape code count, max s):"
cat "$out"/queries/[0-9]* 2> /dev/null | awk '{k = $1 " " $2; c[k]++; if ($3 > m[k]) m[k] = $3}
  END { for (k in c) printf "  %s %d %.1f\n", k, c[k], m[k] }' | sort
echo "query errors seen:"
cat "$out"/queries/last.* 2> /dev/null | jq -r 'objects | .error // .message // empty' 2> /dev/null | cut -c1-160 | sort | uniq -c
echo "peak rss MB: $(sort -n "$out/rss.kb" | tail -1 | awk '{printf "%d", $1 / 1024}')"
query "SELECT count(*) AS spans FROM sigiro_spans WHERE service_name = 'pi-pressure'" "$out/final.count" > /dev/null
echo "pi-pressure spans stored: $(cat "$out/final.count") (accepted x3: $(($(cat "$out"/ingest/* | awk '$2 ~ /^2/' | wc -l) * 3)))"
echo "server errors:"; sed 's/\x1b\[[0-9;]*m//g' "$out/server.log" | { rg -i "error|out of memory|failed" || true; } | sed -E 's/^[^ ]+ +//' | cut -c1-200 | sort | uniq -c | sort -rn | head -10
echo "evidence: $out"
