---
"sigiro": patch
---

Ingest no longer stops for good when a client gives up during overload. If a request was dropped while its project's writer was being opened, the writer connection was closed instead of returned, and every later write failed with `writer already owned by a writer thread` until `sigiro serve` was restarted. The connection now goes back to the pool.
