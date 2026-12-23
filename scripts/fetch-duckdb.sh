#!/usr/bin/env bash
# Copies this system's prebuilt DuckDB (flake.nix `duckdb`) from
# duckdb-static's release cache into the Nix store, downloading through the
# GitHub API with a token.
#
# Nix fetches substitutes anonymously, and GitHub limits anonymous
# downloads per IP. Hosted macOS runners share few addresses, so there the
# release cache's NAR often comes back 403 (Nix reports it as missing), the
# source fallback's tarballs get 403 too, and the build fails. A token
# download has its own limit. Nix still checks the narinfo's signature
# against duckdb-static's key on the copy.
#
# Best effort: on any failure it warns and leaves the normal substituters to
# try. Needs GH_TOKEN (or a gh login).
set -uo pipefail

repo=akshatagarwl/duckdb-static
tag=nix-cache

out=$(nix eval --raw .#duckdb.outPath) || { echo "fetch-duckdb: cannot evaluate .#duckdb" >&2; exit 0; }
if nix path-info "$out" >/dev/null 2>&1; then
  echo "fetch-duckdb: $out is already in the store"
  exit 0
fi

hash=$(basename "$out" | cut -d- -f1)
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
printf 'StoreDir: /nix/store\n' > "$dir/nix-cache-info"

if ! gh release download "$tag" -R "$repo" -D "$dir" -p "$hash.narinfo"; then
  echo "fetch-duckdb: no $hash.narinfo in $repo's $tag release" >&2
  exit 0
fi
nar=$(awk '/^URL: / { print $2 }' "$dir/$hash.narinfo")
mkdir -p "$dir/$(dirname "$nar")"
if ! gh release download "$tag" -R "$repo" -D "$dir/$(dirname "$nar")" -p "$(basename "$nar")"; then
  echo "fetch-duckdb: cannot download $nar" >&2
  exit 0
fi

if nix copy --from "file://$dir" "$out"; then
  echo "fetch-duckdb: copied $out"
else
  echo "fetch-duckdb: nix copy of $out failed" >&2
fi
exit 0
