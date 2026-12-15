# Limits

sigiro puts a limit on everything it waits for or holds, after
[TigerStyle](https://github.com/tigerbeetle/tigerbeetle/blob/main/docs/TIGER_STYLE.md):
every wait, queue and step has a fixed upper bound, so a slow part fails fast
instead of holding everything behind it.

The rule came from a stall. One writer spent eight minutes in a single DuckDB
catalog read. Every ingest request waited behind it, the transform slots
filled up, and sigiro stopped answering until the read ended. Nothing in the
chain had a deadline, so nothing gave up.

## Waits

Each caller that waits gives up at its bound with an error that says to
retry.

| Wait | Bound | Where | On timeout |
|---|---|---|---|
| Queued bytes for an ingest request | 2s | `QUEUE_WAIT` | 503 with `Retry-After` |
| An ingest request's commit | 60s | `COMMIT_WAIT` | 503; a retry with the same request key is stored once |
| A free reader connection | 30s | `READER_WAIT` | query error, retry |
| The query validator | 30s | `READER_WAIT` | query error, retry |
| Another caller opening the same project | 120s | `PROJECT_OPEN_WAIT` | error, retry |
| A query admission slot | 5s | `QUERY_ADMISSION_WAIT` | 429 |
| A running query | 30s | `SIGIRO_QUERY_TIMEOUT_SECONDS` | interrupted |
| SQLite catalog lock | 10s | `CATALOG_BUSY_TIMEOUT_MS` | statement fails |
| Writers at shutdown | 5s | `SIGIRO_SHUTDOWN_TIMEOUT_SECS` | interrupted, reported |
| `launchctl print` for host metrics | 5s | `LAUNCHCTL_TIMEOUT` | killed |

A condition variable wait without a deadline fails the
`no-unbounded-condvar-wait-rust` ast-grep rule.

## DuckDB steps

A writer and its health refresher mark each step they run. The stall watchdog
(`src/stall.rs`) checks every second: a step past a quarter of its limit is
logged once, and a step past its limit is interrupted.

| Step | Limit | Why this long |
|---|---|---|
| Commit | 60s | Its requests stop waiting at `COMMIT_WAIT`. |
| Health refresh | 60s | A few catalog counts; it runs off the writer thread. |
| Maintenance (checkpoint, idle flush) | 15 min | Merges and rewrites files. |
| Retention | 30 min | Deletes a day of data across every table. |

The watchdog never runs DuckDB itself. Interrupting only sets a flag the
statement checks, so the watchdog cannot be held up by what it watches.

## Queues and sizes

| Limit | Bound | Where |
|---|---|---|
| Queued ingest bytes, all projects | 128 MiB | `SIGIRO_INGEST_QUEUE_BYTES` |
| Queued ingest bytes, one project | 32 MiB | `SIGIRO_INGEST_PROJECT_QUEUE_BYTES` |
| One group commit | 8 MiB | `GROUP_COMMIT_BYTES` |
| One ingest request body | 8 MiB | `SIGIRO_MAX_INGEST_BODY_BYTES` |
| Concurrent queries per tenant | 4 | `QUERIES_PER_TENANT` |
| Rows one query returns | 100,000 | `SIGIRO_MAX_RESULT_ROWS` |
| Query memory | 400 MB | `SIGIRO_DUCKDB_MEMORY_LIMIT` |
| Pending health refreshes per project | 1 | `HealthRefresher` |
| Age of the oldest DuckLake snapshot | 1 hour, plus up to an hour until the next checkpoint | `SNAPSHOT_EXPIRY` |

The snapshot bound matters because every DuckLake transaction finds the
latest snapshot with a `MAX(snapshot_id)` subquery that DuckDB's SQLite
scanner runs as a full scan. With snapshots kept for the 7-day data
retention, a catalog held 115,000 of them and each query, commit and health
count paid for reading them all.

## Adding a wait

Give it a bound, say why the bound is that size, add it to this page, and
test what happens when it runs out. `a_stuck_commit_times_out_is_interrupted_and_ingest_recovers`
in `src/inserter/writer_tests.rs` shows the shape: stall a step on purpose,
then check that callers give up at their deadlines, other work keeps going,
and the system recovers.
