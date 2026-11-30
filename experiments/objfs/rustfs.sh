#!/usr/bin/env bash
# Run a throwaway RustFS on 127.0.0.1:$PORT (default 39930) with the bucket
# `objfs-bench`, in the foreground, until interrupted. State lives in a
# temporary directory that is removed on exit.
set -euo pipefail

port=${PORT:-39930}
dir=$(mktemp -d "${TMPDIR:-/tmp}/objfs-rustfs.XXXXXX")
trap 'kill "${pid:-}" 2>/dev/null; wait; rm -rf "$dir"' EXIT

mkdir -p "$dir/data"
RUSTFS_ACCESS_KEY=rustfsadmin RUSTFS_SECRET_KEY=rustfsadmin \
  nix run nixpkgs#rustfs -- server --address "127.0.0.1:$port" "$dir/data" >"$dir/rustfs.log" 2>&1 &
pid=$!

ready=0
for _ in $(seq 300); do
  curl -fs "http://127.0.0.1:$port/health/ready" >/dev/null && ready=1 && break
  sleep 1
done
if ((!ready)); then
  tail -5 "$dir/rustfs.log" >&2
  exit 1
fi

export HOME=$dir/rc XDG_CONFIG_HOME=$dir/rc
mkdir -p "$HOME"
nix run nixpkgs#rustfs-cli -- alias set bench "http://127.0.0.1:$port" rustfsadmin rustfsadmin >/dev/null
nix run nixpkgs#rustfs-cli -- bucket create --ignore-existing bench/objfs-bench >/dev/null
echo "rustfs ready on 127.0.0.1:$port (bucket objfs-bench)"
wait "$pid"
