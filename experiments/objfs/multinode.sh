#!/usr/bin/env bash
# Multi-process checks for duckdb_object_storage on S3. Each check runs
# separate DuckDB processes against one bucket, the way separate nodes would:
#
#   lag [CKPT]   one writer commits a row every 100 ms for DUR seconds
#                (default 60), checkpointing every CKPT seconds (0 = never);
#                two read-only processes poll once a second, one re-attaching
#                before every poll and one staying attached. Prints how old
#                the newest row each reader sees is.
#   takeover     process A commits every 50 ms and prints an ack per commit;
#                after 10 s process B attaches read-write and commits too.
#                Prints A's acks against what a fresh reader finds afterwards.
#   fanout N     writes N projects of ROWS rows (default 100000) each, then a
#                new process attaches all N read-only and runs UNION ALL
#                queries. Prints attach and query times, peak RSS and the
#                object-store requests it made.
#   quack        a read-only process serves one project over quack; a plain
#                DuckDB client queries it with quack_query.
#
# Needs `rustfs.sh` running (PORT, default 39930). Outputs stay in
# ${OUT:-~/.cache/objfs-run/multinode}/<check>.
set -euo pipefail

check=${1:?usage: multinode.sh lag|takeover|fanout|quack [arg]}
here=$(cd "$(dirname "$0")" && pwd)
duckdb=${DUCKDB:-$("$here/duckdb.sh")}
gnutime=$(type -P time)
port=${PORT:-39930}
prefix=multinode-$check-$(date +%s)-$$
out=${OUT:-${XDG_CACHE_HOME:-$HOME/.cache}/objfs-run/multinode}/$check
rm -rf "$out"
mkdir -p "$out"
cd "$out"

pre="LOAD httpfs;
LOAD duckdb_object_storage;
CREATE SECRET bench (TYPE S3, KEY_ID 'rustfsadmin', SECRET 'rustfsadmin',
  REGION 'us-east-1', ENDPOINT '127.0.0.1:$port', USE_SSL false, URL_STYLE 'path');
SET duckdb_objfs_backend = 's3';
SET duckdb_objfs_bucket = 'objfs-bench';
SET duckdb_objfs_root = '$prefix';"

run() { "$duckdb" -no-agent -noheader -csv "$@"; }

# Feed statements to a long-running process: `every SECONDS UNTIL CMD...`
# echoes CMD's output each SECONDS until $SECONDS reaches UNTIL.
every() {
  local step=$1 until=$2
  shift 2
  while ((SECONDS < until)); do
    "$@"
    sleep "$step"
  done
}

lag_summary() {
  # Rows: at_ms,newest_ms,count. Lag is how old the newest visible row is.
  awk -F, -v name="$1" '
    NF == 3 && $1 ~ /^[0-9]+$/ {
      if ($2 == "") { empty++; next }
      lag[++n] = $1 - $2
    }
    END {
      asort(lag)
      printf "%-9s polls %3d  empty %2d  lag ms p50 %6d  p90 %6d  max %6d\n",
        name, n + empty, empty, lag[int(n * 0.5) + 1], lag[int(n * 0.9) + 1], lag[n]
    }' "$1.out"
}

lag() {
  local dur=${DUR:-60} ckpt=${1:-0} i=0 last=$SECONDS end
  end=$((SECONDS + dur + 4))
  {
    echo "$pre"
    echo "ATTACH 'duckdb_objfs://p.db' AS db;"
    echo "CREATE TABLE db.t (i BIGINT, ts BIGINT); CHECKPOINT db;"
    while ((SECONDS < end)); do
      echo "INSERT INTO db.t VALUES ($i, epoch_ms(now()));"
      i=$((i + 1))
      if ((ckpt > 0 && SECONDS - last >= ckpt)); then
        echo "CHECKPOINT db;"
        last=$SECONDS
      fi
      sleep 0.1
    done
  } | run >writer.out 2>writer.err &
  sleep 3
  end=$((SECONDS + dur))
  poll="SELECT epoch_ms(now()), max(ts), count(*) FROM db.t;"
  {
    echo "$pre"
    every 1 "$end" echo "DETACH DATABASE IF EXISTS db;
ATTACH 'duckdb_objfs://p.db' AS db (READ_ONLY); $poll"
  } | run >reattach.out 2>reattach.err &
  {
    echo "$pre"
    echo "ATTACH 'duckdb_objfs://p.db' AS db (READ_ONLY);"
    every 1 "$end" echo "$poll"
  } | run >stay.out 2>stay.err &
  wait
  echo "lag: writer commits every 100 ms, checkpoint every ${ckpt}s (0 = never), ${dur}s"
  echo "writer errors: $(wc -l <writer.err)"
  lag_summary reattach
  lag_summary stay
  for f in reattach stay; do
    [[ -s $f.err ]] && echo "$f errors: $(sort "$f.err" | uniq -c | sort -rn | head -3)"
  done
}

takeover() {
  local i=0 end
  end=$((SECONDS + 25))
  {
    echo "$pre"
    echo "ATTACH 'duckdb_objfs://p.db' AS db;"
    echo "CREATE TABLE db.t (i BIGINT, who VARCHAR, ts BIGINT); CHECKPOINT db;"
    while ((SECONDS < end)); do
      echo "INSERT INTO db.t VALUES ($i, 'a', epoch_ms(now())); SELECT 'ack', $i, epoch_ms(now());"
      i=$((i + 1))
      sleep 0.05
    done
    echo "CHECKPOINT db;"
  } | run >a.out 2>a.err &
  sleep 10
  local b_at
  b_at=$(date +%s%3N)
  {
    echo "$pre"
    echo "ATTACH 'duckdb_objfs://p.db' AS db;"
    echo "SELECT 'b-sees', count(*), max(i) FROM db.t;"
    for j in $(seq 0 99); do
      echo "INSERT INTO db.t VALUES ($j, 'b', epoch_ms(now()));"
      sleep 0.05
    done
    echo "CHECKPOINT db;"
  } | run >b.out 2>b.err
  wait
  # A fresh process gets a new SlateDB reader, so it sees the latest manifest.
  run -c "$pre
ATTACH 'duckdb_objfs://p.db' AS db (READ_ONLY);
SELECT who, count(*), min(i), max(i), count(DISTINCT i) FROM db.t GROUP BY who ORDER BY who;" \
    >final.out 2>final.err
  echo "takeover: B attached read-write at +10 s (epoch ms $b_at)"
  awk -F, -v b="$b_at" '$1 == "ack" {
      n++; last = $2
      if ($3 < b) before++; else { after++; if (!first) first = $2 }
    }
    END { printf "A acks: %d (last i=%s), before B %d, after B %d (first after: i=%s)\n",
      n, last, before, after, first }' a.out
  echo "A errors: $(wc -l <a.err); first: $(head -c 300 a.err | head -1)"
  echo "B saw at attach: $(grep '^b-sees' b.out)"
  echo "B errors: $(wc -l <b.err); first: $(head -1 b.err | head -c 300)"
  echo "fresh reader (who,count,min,max,distinct):"
  cat final.out final.err
}

fanout() {
  local n=${1:-10} rows=${ROWS:-100000}
  {
    echo "$pre"
    for p in $(seq "$n"); do
      echo "ATTACH 'duckdb_objfs://projects/p$p.db' AS p;"
      echo "CREATE TABLE p.logs AS SELECT TIMESTAMPTZ '2026-01-01' + to_microseconds(range * 1000) AS ts,
  'svc-' || (range % 7) AS service, (hash(range) % 1000)::INT AS ms,
  'request ' || range || ' handled' AS body FROM range($rows);"
      echo "CHECKPOINT p; DETACH p;"
    done
  } | run >build.out 2>build.err
  [[ -s build.err ]] && head -3 build.err
  {
    echo "$pre"
    echo ".timer on"
    for p in $(seq "$n"); do
      echo "ATTACH 'duckdb_objfs://projects/p$p.db' AS p$p (READ_ONLY);"
    done
    local union=""
    for p in $(seq "$n"); do
      union+="${union:+ UNION ALL }SELECT $p AS project, * FROM p$p.logs"
    done
    echo "SELECT count(*), avg(ms) FROM ($union);"
    echo "SELECT project, service, count(*), avg(ms) FROM ($union)
  WHERE ts >= TIMESTAMPTZ '2026-01-01 00:01:00' AND ts < TIMESTAMPTZ '2026-01-01 00:01:10'
  GROUP BY ALL ORDER BY ALL LIMIT 3;"
    echo ".timer off"
    echo "SELECT 'io', operation, request_count FROM duckdb_objfs_io_stats() ORDER BY 2;"
  } >query.sql
  "$gnutime" -f 'rss_kb %M wall_s %e' "$duckdb" -no-agent -noheader -csv \
    <query.sql >query.out 2>query.err
  echo "fanout: $n projects x $rows rows, one read-only process"
  awk '/^Run Time/ { t[++k] = $5 }
    END {
      for (i = 1; i <= k - 2; i++) { attach += t[i]; if (t[i] > max) max = t[i] }
      printf "attach all: %.3f s (slowest one %.3f s)\n", attach, max
      printf "UNION ALL count/avg: %.3f s, filtered group-by: %.3f s\n", t[k - 1], t[k]
    }' query.out
  grep -v '^Run Time' query.out | grep -v '^io,' | head -4
  grep '^io,' query.out | tr '\n' ' '
  echo
  grep '^rss_kb' query.err
  grep -v '^rss_kb' query.err | head -3
}

quack() {
  local qport=${QPORT:-39941} token=spike-token-1234
  {
    echo "$pre"
    echo "ATTACH 'duckdb_objfs://p.db' AS db;"
    echo "CREATE TABLE db.logs AS SELECT range AS i, 'svc-' || (range % 7) AS service,
  (hash(range) % 1000)::INT AS ms FROM range(1000000);"
    echo "CHECKPOINT db;"
  } | run >build.out 2>build.err
  {
    echo "$pre"
    echo "LOAD quack;"
    echo "ATTACH 'duckdb_objfs://p.db' AS db (READ_ONLY);"
    echo "SELECT listen_uri FROM quack_serve('quack://127.0.0.1:$qport', token := '$token');"
    sleep 30
  } | run >serve.out 2>serve.err &
  sleep 5
  local q="SELECT service, count(*) AS n, avg(ms) AS ms FROM db.logs WHERE i % 10 = 0 AND service <> ''svc-0'' GROUP BY service ORDER BY service"
  {
    echo "LOAD quack;"
    echo ".timer on"
    echo "SELECT * FROM quack_query('quack://127.0.0.1:$qport', '$q', token := '$token');"
    echo "SELECT count(*) FROM quack_query('quack://127.0.0.1:$qport', 'SELECT * FROM db.logs', token := '$token');"
    echo "SELECT count(*) FROM quack_query('quack://127.0.0.1:$qport', 'SELECT * FROM db.logs WHERE i < 1000', token := '$token');"
  } | run >client.out 2>client.err
  {
    echo "$pre"
    echo "ATTACH 'duckdb_objfs://p.db' AS db (READ_ONLY);"
    echo "${q//\'\'/\'};"
  } | run >direct.out 2>direct.err
  wait
  echo "quack: serving an objfs read-only attach on 127.0.0.1:$qport"
  echo "serve: $(cat serve.out) $(head -2 serve.err)"
  echo "client:"
  cat client.out
  head -3 client.err
  if diff <(grep '^svc' client.out) <(grep '^svc' direct.out) >/dev/null; then
    echo "remote group-by == direct read: yes"
  else
    echo "remote group-by == direct read: NO"
    cat direct.out direct.err
  fi
}

case $check in
lag | takeover | fanout | quack) "$check" "${@:2}" ;;
*)
  echo "unknown check: $check" >&2
  exit 2
  ;;
esac
