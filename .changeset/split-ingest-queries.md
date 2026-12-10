---
"sigiro": minor
---

Heavy queries no longer slow down or fail ingest. Each project now runs two DuckDB instances on one SQLite DuckLake catalog: ingest has its own memory limit (`SIGIRO_DUCKDB_INGEST_MEMORY_LIMIT`, default 256MB, at most 2 threads), and queries keep `SIGIRO_DUCKDB_MEMORY_LIMIT` and `SIGIRO_DUCKDB_THREADS`. A query that runs out of memory now fails alone.

This is storage format 4. sigiro refuses a data directory written by an earlier release: stop sigiro, move each project directory aside (or delete it), and start again.
