#!/usr/bin/env bash
# Run bench.sh over every target and workload, REPS times each, appending
# TSV rows to $1 (default results.tsv). Start rustfs.sh first.
set -euo pipefail

out=${1:-results.tsv}
reps=${REPS:-3}
here=$(cd "$(dirname "$0")" && pwd)
targets=(native ducklake objfs ducklake-s3 objfs-s3)

[[ -s $out ]] || printf 'target\tmode\tbatches\trows\tp50_ms\tp99_ms\tmax_ms\ttotal_s\trows_per_s\tcheckpoint_ms\treopen_ms\treopened_rows\tfiles\tbytes\n' >"$out"

for rep in $(seq "$reps"); do
  for rows in 1 100 5000; do
    for t in "${targets[@]}"; do
      "$here/bench.sh" "$t" 1000 "$rows" >>"$out" || echo "FAIL $t small $rows rep $rep" >&2
    done
  done
  for t in "${targets[@]}"; do
    "$here/bench.sh" "$t" bulk 10000000 >>"$out" || echo "FAIL $t bulk rep $rep" >&2
  done
done
