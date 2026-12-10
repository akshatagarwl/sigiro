---
"sigiro": patch
---

Ingest no longer stops for good when heavy queries run DuckDB out of memory. A commit whose rollback failed is rolled back before the next one, and a project whose database DuckDB invalidated reopens on the next request instead of answering 503 until a restart.
