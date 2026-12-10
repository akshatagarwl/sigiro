# DuckDB out-of-memory repro

Standalone C programs against the official libduckdb (v2.0.1), behind
duckdb/duckdb#30154 (an out-of-memory COMMIT or rollback invalidates the
database) and duckdb/duckdb#30155 (segfault in `UndoBufferPointer::Pin`).

| File | Question |
|---|---|
| `repro.c` | One writer committing small transactions next to readers whose queries exceed `memory_limit`: does the writer survive? (`plain`: invalidated 5 of 5 runs; `ducklake`: crashed 3 of 22) |
| `appender_sqlite.c` | Does sigiro's appender path work on a DuckLake table with a SQLite catalog, and does a second instance see the rows? (yes) |

Build: `cc -O1 -g repro.c -I<libduckdb> -L<libduckdb> -lduckdb -lpthread -o repro`.
