#!/usr/bin/env bash
# Print the path of a DuckDB 2.0.1 CLI that can load community extensions,
# downloading the official release once into ~/.cache/sigiro-objfs.
#
# nixpkgs ships DuckDB 1.5.5, for which `duckdb_object_storage` is not
# published, and duckdb-static has no CLI. The release binary is glibc-linked,
# so on NixOS it needs nix-ld.
set -euo pipefail

version=2.0.1
case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
  asset=duckdb-cli-linux-amd64.tar.gz
  sha256=b676268be4d39e4e41a904442c9796c9914e645cc085c7505f048f2c992b5eca
  ;;
*)
  echo "duckdb.sh: no pinned CLI for $(uname -s)-$(uname -m); set DUCKDB" >&2
  exit 1
  ;;
esac

dir=${XDG_CACHE_HOME:-$HOME/.cache}/sigiro-objfs/$version
if [[ ! -x $dir/duckdb ]]; then
  mkdir -p "$dir"
  curl -fsSL -o "$dir/$asset" "https://github.com/duckdb/duckdb/releases/download/v$version/$asset"
  echo "$sha256  $dir/$asset" | sha256sum -c --quiet
  tar -xzf "$dir/$asset" -C "$dir"
  "$dir/duckdb" -no-agent -c "INSTALL duckdb_object_storage FROM community; INSTALL ducklake; INSTALL httpfs;" >&2
fi
echo "$dir/duckdb"
