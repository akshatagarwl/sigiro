---
"sigiro": patch
---

Expire DuckLake snapshots after an hour instead of with the data retention. Every query, commit and health check scanned the whole snapshot table to find the latest snapshot, so with 7 days of snapshots (115,000 on a busy machine) a `SELECT 1` took 100 to 400 ms; with retention set to 0 the table grew without limit.
