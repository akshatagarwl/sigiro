#!/usr/bin/env bash
# Run src/agent_logs/read.sql and derive.sql in the duckdb CLI (with
# quackie_stack installed) on a pi and a Claude Code log list, then run a query
# over the result. For checking the SQL without building sigiro.
#   scripts/agent-logs-derive.sh "<pi SQL list>" "<claude_code SQL list>" "<query>"
set -euo pipefail
cd "$(dirname "$0")/.."
r=src/agent_logs/read.sql
schema=$(awk '/^-- @@ /{exit} {print}' "$r")
part() { awk -v n="$1" '$0 == "-- @@ " n {p=1; next} /^-- @@ /{p=0} p' "$r" | awk -v f="$2" '{gsub(/\{files\}/, f); print}'; }
duckdb -no-agent -batch -box \
  -c "LOAD quackie_stack; SET threads = 2; SET preserve_insertion_order = false;
      SET VARIABLE idle_minutes = 10; SET VARIABLE spans_per_request = 2000; SET VARIABLE oldest = to_timestamp(0);
      CREATE TABLE done (session_id VARCHAR, run BIGINT); $schema $(part pi "$1") $(part claude_code "$2")" \
  -c "$(cat src/agent_logs/derive.sql)" -c "$3"
