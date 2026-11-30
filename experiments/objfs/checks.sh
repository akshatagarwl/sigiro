#!/usr/bin/env bash
# Behaviour checks for duckdb_object_storage on local disk that matter to
# sigiro, beyond speed:
#
#   space     does SlateDB reclaim the per-commit files while the writer idles?
#   retention does DELETE + CHECKPOINT give disk space back?
#   writers   is a second concurrent writer refused?
#   lockdown  does it keep working after enable_external_access = false?
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
duckdb=${DUCKDB:-$("$here/duckdb.sh")}
work=$(mktemp -d "${TMPDIR:-/tmp}/objfs-checks.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"

usage() { echo "$(find "$1" -type f | wc -l) files $(du -sk "$1" | cut -f1) KiB"; }

attach="LOAD duckdb_object_storage;
SET duckdb_objfs_root = '$work/objfs';
ATTACH 'duckdb_objfs://db.db' AS db;"
insert="INSERT INTO db.logs SELECT now(), 'svc', 'body ' || range FROM range(100);"

echo "== space: 1000 commits of 100 rows, then idle with the database open"
{
  echo "$attach"
  echo "CREATE TABLE db.logs (ts TIMESTAMPTZ, svc VARCHAR, body VARCHAR);"
  for _ in $(seq 1000); do echo "$insert"; done
  echo "SELECT 'written';"
  sleep "${IDLE:-180}"
  echo "SELECT count(*) FROM db.logs;"
} | "$duckdb" -no-agent -noheader -list >space.out 2>&1 &
pid=$!
until grep -q written space.out 2>/dev/null; do sleep 1; done
for t in 0 30 60 120 300 600 900 1200 "${IDLE:-180}"; do
  ((t <= ${IDLE:-180})) || continue
  sleep $((t - ${prev:-0}))
  prev=$t
  echo "  t=${t}s $(usage objfs)"
done
wait "$pid"
echo "  after exit $(usage objfs)"
echo "  CHECKPOINT on reopen:"
"$duckdb" -no-agent -noheader -list -c "$attach CHECKPOINT db;" >/dev/null
echo "  $(usage objfs)"

echo "== retention: delete every row, CHECKPOINT"
"$duckdb" -no-agent -noheader -list -c "$attach DELETE FROM db.logs; CHECKPOINT db;" >/dev/null
echo "  $(usage objfs)"
{
  echo "$attach"
  sleep 60
  echo "SELECT count(*) FROM db.logs;"
} | "$duckdb" -no-agent -noheader -list >/dev/null 2>&1
echo "  after 60s open: $(usage objfs)"

echo "== writers: a second process attaches while the first is open"
{
  echo "$attach"
  echo "$insert"
  echo "SELECT 'first ready';"
  sleep 20
  echo "$insert"
  echo "SELECT 'first done';"
} | "$duckdb" -no-agent -noheader -list >first.out 2>&1 &
pid=$!
until grep -q 'first ready' first.out 2>/dev/null; do sleep 1; done
"$duckdb" -no-agent -noheader -list -c "$attach $insert SELECT 'second done';" >second.out 2>&1 || true
wait "$pid" || true
echo "  second: $(tr '\n' ' ' <second.out | cut -c1-300)"
echo "  first:  $(tr '\n' ' ' <first.out | cut -c1-300)"
echo "  rows now: $("$duckdb" -no-agent -noheader -list -c "$attach SELECT count(*) FROM db.logs;" 2>&1 | tail -n 1)"

echo "== lockdown: attach, then disable external access, then write and reopen"
"$duckdb" -no-agent -noheader -list -c "$attach
SET enable_external_access = false;
$insert
CHECKPOINT db;
SELECT 'locked write ok', count(*) FROM db.logs;" 2>&1 | tail -n 2 | sed 's/^/  /' || true
"$duckdb" -no-agent -noheader -list -c "LOAD duckdb_object_storage;
SET duckdb_objfs_root = '$work/objfs';
SET enable_external_access = false;
ATTACH 'duckdb_objfs://db.db' AS db;
SELECT 'attach after lockdown ok', count(*) FROM db.logs;" 2>&1 | tail -n 2 | sed 's/^/  /' || true
# DuckDB opens the database, its WAL and the WAL's checkpoint file by name.
wal=duckdb_objfs://db.db.wal
"$duckdb" -no-agent -noheader -list -c "LOAD duckdb_object_storage;
SET duckdb_objfs_root = '$work/objfs';
SET allowed_paths = ['duckdb_objfs://db.db', '$wal', '$wal.checkpoint'];
SET enable_external_access = false;
ATTACH 'duckdb_objfs://db.db' AS db;
$insert
CHECKPOINT db;
SELECT 'attach with allowed_paths ok', count(*) FROM db.logs;
SELECT count(*) FROM read_csv('/etc/passwd');" 2>&1 | tail -n 2 | sed 's/^/  /' || true
