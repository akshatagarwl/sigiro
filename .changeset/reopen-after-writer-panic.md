---
"sigiro": patch
---

A project keeps ingesting after its writer thread panics. The panicked thread took the project's writer connection with it, so every later request for that project failed with `writer already owned by a writer thread` until `sigiro serve` was restarted, and `/health` could still answer `ready`. The next request now opens the project again; requests that were queued on the panicked writer get a retryable `503`.
