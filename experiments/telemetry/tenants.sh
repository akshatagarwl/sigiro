#!/usr/bin/env bash
# Many tenants writing at once: N writer processes, one project each, each
# committing COMMITS batches of BATCH spans into DESIGN. Shows whether a shared
# piece (the Postgres catalog, the bucket) limits a node with many projects.
#
#   ./tenants.sh DESIGN N BATCH COMMITS
#
# Prints: design n batch commits wall_s total_rows_s median_p50 worst_p99 failed
set -euo pipefail
cd "$(dirname "$0")"
design=$1 n=$2 batch=$3 commits=$4
out=${TEL_OUT:-$HOME/.cache/tel-out}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
stamp=$(date +%s)

start=$(date +%s.%N)
for i in $(seq "$n"); do
  ./ingest.sh "$design" "$batch" "$commits" "t$n-$design-$i-$stamp" >"$tmp/$i.tsv" 2>"$tmp/$i.err" &
done
wait
end=$(date +%s.%N)

cat "$tmp"/*.tsv >>"$out/tenants-runs.tsv"
failed=$(find "$tmp" -name '*.tsv' -empty | wc -l)
awk -v d="$design" -v n="$n" -v b="$batch" -v c="$commits" -v s="$start" -v e="$end" -v f="$failed" '
  { p50[NR] = $5; if ($6 > w) w = $6 }
  END {
    asort(p50)
    printf "%s\t%d\t%d\t%d\t%.1f\t%.0f\t%s\t%s\t%d\n", d, n, b, c, e - s, NR * b * c / (e - s), p50[int((NR + 1) / 2)], w, f
  }' "$tmp"/*.tsv
