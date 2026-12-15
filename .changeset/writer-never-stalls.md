---
"sigiro": patch
---

A slow DuckDB statement no longer stalls ingest. Storage health is read off the writer thread; every wait for a reader, a project or a commit has a deadline and answers 503 with `Retry-After` when it runs out; and a watchdog logs a DuckDB step that runs long and interrupts it at its limit. `docs/limits.md` lists every bound.
