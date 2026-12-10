#!/usr/bin/env bash
# Spike: can ingest and queries run in separate DuckDB instances that share one
# DuckLake, so a query that runs out of memory cannot fail or invalidate the
# writer? Compares two shared catalogs against today's single-instance file:
#
#   direct  one process, DuckDB catalog file (sigiro today), writer only
#   quack   a catalog process serves catalog.duckdb with quack_serve (loopback);
#           writer and readers attach ducklake:quack:...
#   sqlite  writer and readers attach ducklake:sqlite:catalog.sqlite
#
# Readers run with a small memory_limit and queries that exceed it. Each mode
# reports ms per commit for small inlined batches, alone and next to readers,
# and the time for a fresh process to attach and scan the inlined rows.
#
# usage: experiments/quack-catalog/spike.sh [out-dir]
# env:   SPIKE_COMMITS (1000) SPIKE_ROWS (3) SPIKE_SEED_ROWS (400000)
#        SPIKE_READER_MEMORY (256MB) SPIKE_PORT (9497) SPIKE_MODES ("quack sqlite")
set -euo pipefail

out=${1:-$(mktemp -d /tmp/quack-catalog.XXXXXX)}
commits=${SPIKE_COMMITS:-1000}
rows=${SPIKE_ROWS:-3}
seed=${SPIKE_SEED_ROWS:-400000}
port=${SPIKE_PORT:-9497}
uri="quack:localhost:$port"
token=spike-token
rm -rf "$out" && mkdir -p "$out"
cd "$out"
db() { duckdb -no-agent -batch -noheader -csv "$@"; }
ms() { echo $((($(date +%s%N) - $1) / 1000000)); }
errors() { rg -c Error "$1" || echo 0; }

attach_sql() {
  case $1 in
    direct) echo "LOAD ducklake; ATTACH 'ducklake:direct.ducklake' AS lake (DATA_PATH '$out/direct-data/'); USE lake;" ;;
    quack) echo "LOAD ducklake; LOAD httpfs; LOAD quack;
      CREATE SECRET (TYPE quack, TOKEN '$token', SCOPE '$uri');
      ATTACH 'ducklake:quack:localhost:$port' AS lake (DATA_PATH '$out/quack-data/'); USE lake;" ;;
    sqlite) echo "LOAD ducklake; LOAD sqlite;
      ATTACH 'ducklake:sqlite:$out/catalog.sqlite' AS lake (DATA_PATH '$out/sqlite-data/'); USE lake;" ;;
  esac
}
inserts() {
  local i
  for i in $(seq 1 "$commits"); do
    echo "INSERT INTO spans SELECT now(), 'w-$i-' || range, repeat('a', 60) FROM range($rows);"
  done
}
setup() {
  db -c "$(attach_sql "$1") CALL lake.set_option('data_inlining_row_limit', 1000);
    CREATE TABLE spans (ts TIMESTAMPTZ, span_id VARCHAR, attrs VARCHAR);
    INSERT INTO spans SELECT now(), 'seed-' || range, md5(range::VARCHAR) FROM range($seed);" > /dev/null
}
writer() {
  local start
  start=$(date +%s%N)
  { attach_sql "$1"; inserts; } | db > "$1.$2.log" 2>&1 || true
  echo "  $1 writer $2: $(($(ms "$start") / commits)) ms/commit, errors=$(errors "$1.$2.log")"
}
reader() {
  while :; do
    db -c "SET memory_limit='${SPIKE_READER_MEMORY:-256MB}'; SET threads=4; $(attach_sql "$1")
      SELECT length(string_agg(repeat(span_id || attrs, 20), ',')) FROM spans;
      SELECT count(*) FROM (SELECT repeat(span_id || attrs, 20) s FROM spans ORDER BY s OFFSET 1);" \
      >> "$1.reader.log" 2>&1 || true
  done
}

trap 'exec 3>&- 2>/dev/null; kill $(jobs -p) 2>/dev/null || true' EXIT
mkfifo catalog.in
db catalog.duckdb < catalog.in > catalog.log 2>&1 &
catalog=$!
exec 3> catalog.in
echo "LOAD ducklake; LOAD httpfs; LOAD quack;
  SELECT listen_uri FROM quack_serve('$uri', token := '$token', disable_ssl := true);" >&3
sleep 2

echo "$commits commits of $rows rows each, $seed seed rows, readers at ${SPIKE_READER_MEMORY:-256MB}"
setup direct
writer direct alone
for mode in ${SPIKE_MODES:-quack sqlite}; do
  echo "== $mode"
  setup "$mode"
  writer "$mode" alone
  reader "$mode" & r1=$!
  reader "$mode" & r2=$!
  sleep 2
  writer "$mode" pressure
  kill "$r1" "$r2" 2> /dev/null || true
  wait "$r1" "$r2" 2> /dev/null || true
  echo "  reader outcomes: $(rg -o 'Out of Memory Error|^[0-9]{4,}$|FATAL|INTERNAL' "$mode.reader.log" \
    | sed -E 's/^[0-9]+$/ok/' | sort | uniq -c | tr -s ' ' | tr '\n' ';')"
  start=$(date +%s%N)
  n=$(db -c "$(attach_sql "$mode") SELECT count(*) FROM spans WHERE span_id LIKE 'w-%';" | tail -1)
  echo "  fresh process, attach + scan of $n inlined rows: $(ms "$start") ms"
done
echo "quack catalog process alive: $(kill -0 "$catalog" 2> /dev/null && echo yes || echo no), rss $(($(ps -o rss= -p "$catalog") / 1024)) MB"
