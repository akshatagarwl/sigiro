---
"sigiro": patch
---

`/v1/query` returns an INTERVAL too long for 64-bit microseconds as exact text, like a large HUGEINT, instead of a wrong number.
