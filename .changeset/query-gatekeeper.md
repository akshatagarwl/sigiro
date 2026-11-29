---
"sigiro": minor
---

One SQL policy now decides what every query surface runs: DuckDB's gatekeeper extension (v0.4.5), compiled into `sigiro serve` and into the hosted Workers' DuckDB. `/v1/query` (self-hosted and hosted) and the quack edge behind federated `sigiro query` accept any read-only statement gatekeeper allows over the `sigiro_*` tables: `WITH` and `WITH RECURSIVE`, `DESCRIBE`, `SUMMARIZE`, `PIVOT`, and every function on gatekeeper's reviewed default list (`string_agg`, `list`, `list_distinct`, `json_valid`, `left`, `md5`, `arg_max` and more). The hand-kept sqlparser allowlist is gone. `information_schema`, `pragma_database_size()`, `nvl` and `list_aggregate` are no longer available; use `DESCRIBE <table>` to list columns and `coalesce` for `nvl`. A refused query returns 400 with the rule it broke.
