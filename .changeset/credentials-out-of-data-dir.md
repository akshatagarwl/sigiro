---
"sigiro": patch
---

The CLI's hosted login now lives in `~/.config/sigiro/credentials.sops.json` on every platform. On macOS it was in `~/Library/Application Support/sigiro`, the same directory `sigiro serve` keeps its data in, so clearing the data for a schema upgrade also signed you out. An existing login there is moved on first use.
