#!/usr/bin/env bash
set -euo pipefail
# Paths below are repo-relative; `pnpm run build:wasm` starts in cloud/.
cd "$(dirname "$0")/.."

# The flake builds the module and its wasm-bindgen glue (nix/rust.nix).
out=$(nix build .#segments-wasm --no-link --print-out-paths)
rm -rf cloud/vendor/segments-wasm
mkdir -p cloud/vendor/segments-wasm
cp "$out"/* cloud/vendor/segments-wasm/
chmod -R u+w cloud/vendor/segments-wasm
gzip -9 -c cloud/vendor/segments-wasm/sigiro_segments_wasm_bg.wasm | wc -c | tr -d ' '
