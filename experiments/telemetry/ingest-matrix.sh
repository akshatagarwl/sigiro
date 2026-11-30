#!/usr/bin/env bash
# Commit latency, throughput and object-store requests for every design at
# every batch size, REPS times, into $TEL_OUT/ingest.tsv. Needs env.sh.
set -euo pipefail
cd "$(dirname "$0")"
out=${TEL_OUT:-$HOME/.cache/tel-out}
mkdir -p "$out"
reps=${REPS:-3}
designs=${DESIGNS:-native lake-local lake-pg-s3 lake-pg-s3-inline objfs-s3}

# batch:commits. Rows per run stay between 50k and 3M.
sizes=${SIZES:-1000:50 10000:30 100000:10 1000000:3}

for lat in ${LATENCIES:-20}; do
  ./latency.sh "$lat" >/dev/null
  for rep in $(seq "$reps"); do
    for size in $sizes; do
      for design in $designs; do
        # Inlining only changes commits under its 1,000-row limit.
        [[ $design == lake-pg-s3-inline && ${size%:*} -gt 1000 ]] && continue
        ./ingest.sh "$design" "${size%:*}" "${size#*:}" >>"$out/ingest.tsv" || echo "failed: $design $size rep $rep" >&2
      done
    done
  done
done
echo finished
