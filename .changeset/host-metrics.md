---
"sigiro": minor
---

`sigiro serve` now records the machine it runs on with nothing to set up: once a minute it stores CPU, load, memory, swap, disk, network, process count and uptime as the semantic conventions' `system.*` metrics in the `default` project (`service.name` `sigiro.host`). On macOS it also counts the user's launchd jobs and logs each job that starts, stops or restarts, so a service restart that left its dependents running shows up in queries. `SIGIRO_HOST_METRICS=off` turns it off.
