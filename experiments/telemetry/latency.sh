#!/usr/bin/env bash
# Set the simulated object-store latency to $1 ms each way (0 removes it).
set -euo pipefail
api=http://127.0.0.1:39953/proxies/s3/toxics
for name in latency_downstream latency_upstream; do
  curl -fs -X DELETE "$api/$name" >/dev/null || true
done
if (($1 > 0)); then
  for stream in downstream upstream; do
    curl -fs -X POST "$api" -d "{\"name\":\"latency_$stream\",\"type\":\"latency\",\"stream\":\"$stream\",\"attributes\":{\"latency\":$1}}" >/dev/null
  done
fi
curl -fs "$api" | jq -c '[.[] | {stream, latency: .attributes.latency}]'
