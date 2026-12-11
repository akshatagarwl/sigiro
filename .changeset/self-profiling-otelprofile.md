---
"sigiro": patch
---

Self-profiling (`SIGIRO_SELF_PROFILING=true`) now uses [otelprofile](https://github.com/akshatagarwl/otelprofile-rs) in place of pprof-rs. CPU samples keep the callers of system-library and frameless functions, carry their thread's name on macOS and Linux musl, and link to the span they ran in. The heap-profiling hint names the right variable on macOS (`_RJEM_MALLOC_CONF`).
