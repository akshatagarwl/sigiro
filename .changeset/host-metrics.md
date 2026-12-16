---
"sigiro": minor
---

`sigiro serve` now records the machine it runs on with nothing to set up: once a minute it stores the semantic conventions' `system.*` metrics in the `default` project (`service.name` `sigiro.host`): CPU time and utilization per logical CPU and mode, load, memory, swap, each filesystem, network bytes, packets, errors and drops, processes by state, and uptime, with conventional resource attributes (`os.type` `darwin` or `linux`, `host.arch` `amd64` or `arm64`). On macOS it also counts the user's launchd jobs (`sigiro.launchd.job.count`) and logs each job that starts, stops or restarts (`sigiro.launchd.job.change`), so a service restart that left its dependents running shows up in queries. The readings come from seven small DuckDB extensions compiled into the binary. `SIGIRO_HOST_METRICS=off` turns it off.
