#!/usr/bin/env bash
# Regenerates src/secrets/kingfisher/ from a checkout of mongodb/kingfisher:
#
#   tools/kingfisher-rules/update.sh ~/src/kingfisher
#
# Keeps what redaction needs from Kingfisher's generated rule catalog (Betterleaks, Veles and
# Kingfisher's own rules): each visible rule's pattern, keywords, secret group, false-positive
# filter, minimum entropy and pattern requirements. Drops validation, revocation, examples and the
# rules that only apply to a file path. The Betterleaks filters repeat, so each distinct one is
# stored once and rules refer to it by index.
set -euo pipefail

src=${1:?usage: update.sh <kingfisher checkout>}
here=$(cd "$(dirname "$0")" && pwd)
out="$here/../../src/secrets/kingfisher"
rules="$src/crates/kingfisher-rules/generated/rules"
rev=$(git -C "$src" rev-parse HEAD)

mkdir -p "$out"
for f in betterleaks kingfisher veles; do
  yq -o=json -I0 '.rules' "$rules/$f.yml"
done | jq -s --arg rev "$rev" '
  [.[][] | select(.visible != false and .path == null)] as $rules
  | ([$rules[] | .betterleaks_filter | select(. != null)] | unique) as $filters
  | {
      source: {repository: "https://github.com/mongodb/kingfisher", revision: $rev},
      filters: $filters,
      rules: [$rules[] | {
        id,
        pattern,
        keywords: [(.keywords // [])[] | ascii_downcase],
        group: (.betterleaks_secret_group // 0),
        filter: (.betterleaks_filter as $f | if $f == null then null
                 else ($filters | index([$f])) end),
        min_entropy: (.min_entropy // null),
        requirements: (.pattern_requirements // null
                       | if . == null then null
                         else {min_digits, min_uppercase, min_lowercase, ignore_if_contains} end)
      }]
    }' > "$out/rules.json"

cp "$src/LICENSE" "$out/LICENSE"
cp "$src/NOTICE" "$out/NOTICE"
cp "$src/crates/kingfisher-rules/generated/NOTICES.txt" "$out/NOTICES.txt"
echo "$(jq '.rules | length' "$out/rules.json") rules, $(jq '.filters | length' "$out/rules.json") filters from $rev"
