---
"sigiro": patch
---

`sigiro serve` with `SIGIRO_QUERY_SURFACE=quack` starts again on a local data dir. It used to exit with `failed to read quack's extension_version from duckdb_extensions()`, because the version check ran after the filesystem lockdown (#232).
