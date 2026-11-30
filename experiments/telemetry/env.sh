#!/usr/bin/env bash
# Start the services the telemetry design experiments need, in the foreground,
# until interrupted. State lives in a temporary directory removed on exit.
#
#   RustFS        127.0.0.1:39950   bucket `tel`, keys rustfsadmin/rustfsadmin
#   toxiproxy     127.0.0.1:39951 -> 39950, adding LATENCY_MS (default 20) on
#                 each direction, so a request pays about 2 x LATENCY_MS, close
#                 to the ~40 ms time to first byte measured on Cloudflare R2
#   Postgres 17   127.0.0.1:39952   db `lake`, user `postgres`, trust auth
#
# Prints "env ready" once all three answer.
set -euo pipefail

latency=${LATENCY_MS:-20}
dir=$(mktemp -d "${TMPDIR:-/tmp}/tel-env.XXXXXX")
pids=()
trap 'kill "${pids[@]}" 2>/dev/null; pg_ctl -D "$dir/pg" -m immediate stop >/dev/null 2>&1; wait; rm -rf "$dir"' EXIT

bin() { echo "$(nix build --no-link --print-out-paths "nixpkgs#$1^out")/bin"; }
PATH=$(bin postgresql_17):$(bin toxiproxy):$(bin rustfs):$(bin rustfs-cli):$PATH

mkdir -p "$dir/s3"
RUSTFS_ACCESS_KEY=rustfsadmin RUSTFS_SECRET_KEY=rustfsadmin \
  rustfs server --address 127.0.0.1:39950 "$dir/s3" >"$dir/rustfs.log" 2>&1 &
pids+=($!)

toxiproxy-server -host 127.0.0.1 -port 39953 >"$dir/toxi.log" 2>&1 &
pids+=($!)

initdb -D "$dir/pg" -U postgres -A trust >/dev/null
pg_ctl -D "$dir/pg" -l "$dir/pg.log" -o "-p 39952 -k $dir -c listen_addresses=127.0.0.1 -c max_connections=200" start >/dev/null
createdb -h 127.0.0.1 -p 39952 -U postgres lake

wait_for() {
  for _ in $(seq 300); do
    "$@" >/dev/null 2>&1 && return 0
    sleep 1
  done
  echo "env.sh: never ready: $*" >&2
  exit 1
}
wait_for curl -fs http://127.0.0.1:39950/health/ready
wait_for curl -fs http://127.0.0.1:39953/version

export HOME=$dir/rc XDG_CONFIG_HOME=$dir/rc
mkdir -p "$HOME"
rc alias set tel http://127.0.0.1:39950 rustfsadmin rustfsadmin >/dev/null
rc bucket create --ignore-existing tel/tel >/dev/null

toxiproxy-cli -h 127.0.0.1:39953 create --listen 127.0.0.1:39951 --upstream 127.0.0.1:39950 s3 >/dev/null
if ((latency > 0)); then
  toxiproxy-cli -h 127.0.0.1:39953 toxic add -t latency -a "latency=$latency" -d s3 >/dev/null
  toxiproxy-cli -h 127.0.0.1:39953 toxic add -t latency -a "latency=$latency" -u s3 >/dev/null
fi

echo "env ready (latency ${latency} ms each way)"
wait "${pids[0]}"
