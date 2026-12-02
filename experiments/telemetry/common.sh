# Shared pieces of the telemetry design experiments. Source it.
# shellcheck shell=bash

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
duckdb=${DUCKDB:-$("$here/../objfs/duckdb.sh")}
export duckdb

# Through toxiproxy (simulated object-store latency) and direct (for counting
# objects without paying it).
S3_PROXY=127.0.0.1:39951
export S3_DIRECT=127.0.0.1:39950
PG="dbname=lake host=127.0.0.1 port=39952 user=postgres"
BUCKET=tel

# TEL_TARGET=r2 points every design at a real Cloudflare R2 bucket instead of
# RustFS behind toxiproxy. $TEL_R2_ENV (default ~/.cache/r2-run/r2.env) holds
# R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY, R2_ENDPOINT and R2_BUCKET. Postgres
# stays local, so env.sh is still needed.
if [[ ${TEL_TARGET:-} == r2 ]]; then
  # shellcheck disable=SC1090
  source "${TEL_R2_ENV:-$HOME/.cache/r2-run/r2.env}"
  BUCKET=$R2_BUCKET
fi

# The latency label of a result row: the toxiproxy delay, or "r2".
tel_latency() {
  if [[ ${TEL_TARGET:-} == r2 ]]; then
    echo r2
  else
    curl -fs http://127.0.0.1:39953/proxies/s3/toxics | jq '[.[].attributes.latency] | add // 0'
  fi
}

s3_secret() {
  if [[ ${TEL_TARGET:-} == r2 ]]; then
    echo "LOAD httpfs;
CREATE OR REPLACE SECRET tel (TYPE S3, KEY_ID '$R2_ACCESS_KEY_ID', SECRET '$R2_SECRET_ACCESS_KEY',
  REGION 'auto', ENDPOINT '$R2_ENDPOINT', URL_STYLE 'path');"
    return
  fi
  echo "LOAD httpfs;
CREATE OR REPLACE SECRET tel (TYPE S3, KEY_ID 'rustfsadmin', SECRET 'rustfsadmin',
  REGION 'us-east-1', ENDPOINT '${1:-$S3_PROXY}', USE_SSL false, URL_STYLE 'path');"
}

# The SQL that attaches design $1 as `db`, for run prefix $2 (S3 prefix, local
# directory and Postgres schema all derive from it). $3 is RW or READ_ONLY.
attach() {
  local design=$1 run=$2 mode=${3:-RW} ro=""
  [[ $mode == READ_ONLY ]] && ro=", READ_ONLY"
  local local_dir=${TEL_WORK:-$HOME/.cache/tel-work}/$run
  mkdir -p "$local_dir"
  case $design in
  native)
    echo "ATTACH '$local_dir/native.duckdb' AS db (${ro#, });" | sed 's/ ()//'
    ;;
  lake-local)
    echo "LOAD ducklake;
ATTACH 'ducklake:$local_dir/catalog.ducklake' AS db (DATA_PATH '$local_dir/data/', DATA_INLINING_ROW_LIMIT 1000$ro);"
    ;;
  lake-pg-s3 | lake-pg-s3-inline)
    local inline=0
    [[ $design == lake-pg-s3-inline ]] && inline=${TEL_INLINE:-1000}
    echo "$(s3_secret)
LOAD ducklake; LOAD postgres;
ATTACH 'ducklake:postgres:$PG' AS db (DATA_PATH 's3://$BUCKET/$run/', METADATA_SCHEMA '${run//-/_}', DATA_INLINING_ROW_LIMIT $inline$ro);"
    ;;
  objfs-s3)
    echo "$(s3_secret)
LOAD duckdb_object_storage;
SET duckdb_objfs_backend = 's3';
SET duckdb_objfs_bucket = '$BUCKET';
SET duckdb_objfs_root = '$run';
ATTACH 'duckdb_objfs://tel.db' AS db (${ro#, });" | sed 's/ ()//'
    ;;
  *)
    echo "unknown design: $design" >&2
    return 2
    ;;
  esac
}

# OTLP-like spans: rows [$1, $1+$2), $3 microseconds apart from 2026-01-01.
# 8 spans per trace, 20 services, 200 span names, 1% errors, ~400 bytes of
# attribute JSON per row, like a typical instrumented HTTP service.
spans() {
  local off=$1 n=$2 step=$3
  echo "SELECT
  TIMESTAMPTZ '2026-01-01 00:00:00+00' + to_microseconds(i * $step) AS timestamp,
  TIMESTAMPTZ '2026-01-01 00:00:00+00' + to_microseconds(i * $step + d) AS end_timestamp,
  d AS duration,
  md5((i // 8)::VARCHAR) AS trace_id,
  substr(md5(i::VARCHAR), 1, 16) AS span_id,
  CASE WHEN i % 8 = 0 THEN NULL ELSE substr(md5((i - 1)::VARCHAR), 1, 16) END AS parent_span_id,
  'svc-' || (h % 20) AS service_name,
  'k8s-ns-' || (h % 4) AS service_namespace,
  'pod-' || (h % 20) || '-' || (h % 5) AS service_instance_id,
  'GET /api/v1/resource/' || (h % 200) AS span_name,
  (h % 5)::INTEGER AS span_kind,
  CASE WHEN h % 100 = 0 THEN 2 ELSE 0 END AS status_code,
  CASE WHEN h % 100 = 0 THEN 'upstream timeout' END AS status_message,
  '{\"host.name\":\"node-' || (h % 50) || '\",\"cloud.region\":\"eu-west-1\",\"k8s.pod.name\":\"pod-' || (h % 20) || '-' || (h % 5) || '\",\"telemetry.sdk.language\":\"go\",\"telemetry.sdk.version\":\"1.31.0\"}' AS resource_attributes,
  'go.opentelemetry.io/contrib/instrumentation/net/http/otelhttp' AS scope_name,
  '0.56.0' AS scope_version,
  '{\"http.request.method\":\"GET\",\"http.route\":\"/api/v1/resource/' || (h % 200) || '\",\"http.response.status_code\":' || CASE WHEN h % 100 = 0 THEN 504 ELSE 200 END || ',\"user.id\":\"u-' || (h % 100000) || '\",\"net.peer.ip\":\"10.' || (h % 250) || '.' || ((h // 250) % 250) || '.' || ((h // 62500) % 250) || '\",\"request.id\":\"' || md5(h::VARCHAR) || '\"}' AS span_attributes,
  (0)::INTEGER AS flags
FROM (SELECT range AS i, hash(range) AS h, (100 + hash(range) % 250000)::BIGINT AS d
      FROM range($off, $off + $n))"
}

# Print "p50 p99 max sum count" (ms) of the `Run Time` lines in file $1,
# skipping the first $2.
timings() {
  awk -v skip="${2:-0}" '/^Run Time/ {n++; if (n > skip) t[++k] = $5 * 1000}
    END {
      if (!k) { print "NA NA NA NA 0"; exit }
      asort(t); s = 0; for (i = 1; i <= k; i++) s += t[i]
      printf "%.0f %.0f %.0f %.0f %d\n", t[int((k - 1) * 0.5) + 1], t[int((k - 1) * 0.99) + 1], t[k], s, k
    }' "$1"
}
