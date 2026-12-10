# Shared DuckLake catalog spike

`spike.sh` asks whether ingest and queries can run in separate DuckDB instances
that share one DuckLake, so a query that runs out of memory cannot fail the
writer. Results on an M4 (256 MB readers running out-of-memory queries):

| Catalog | Writer alone | Next to readers | Writer errors |
|---|---|---|---|
| DuckDB file, one instance (today) | 10 ms/commit | — | — |
| Quack (`quack_serve`) | 30 ms/commit | 32 ms/commit | 0 |
| SQLite | 11 ms/commit | 24 ms/commit | 0 |

The readers hit out of memory 140 to 155 times and the writer never noticed.
