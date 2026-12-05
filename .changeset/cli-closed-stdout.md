---
"sigiro": patch
---

Client commands (`sigiro status`, `auth`, `mcp` and the rest) now end quietly when the program reading their output exits first, as in `sigiro status | head`, instead of panicking with `failed printing to stdout: Broken pipe` and exit code 101. `sigiro serve` is unchanged: a client that disconnects mid-response cannot stop it.
