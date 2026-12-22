---
"sigiro": patch
---

A request retried at once after DuckDB invalidated a project's database now reaches the reopened project. Before, it could still queue behind the invalidated database and fail a second time with "it reopens on the next request, retry".
