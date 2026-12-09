---
"sigiro": patch
---

The CLI and `sigiro mcp` retry a 429 once after the server's `Retry-After` (1 to 5 seconds), and a second 429 now names its cause, such as a full per-tenant query queue, instead of "Rate limited. Try again later."
