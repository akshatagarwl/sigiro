---
"sigiro": patch
---

`sigiro serve` logs every query it runs with `wait_ms` (time waiting for a query slot) and `run_ms`, under the endpoint that ran it, including `describe_service`, service discovery and trace lookups, and logs each query that never got a slot.
