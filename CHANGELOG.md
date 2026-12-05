# Changelog

<!-- Changesets inserts each release above the newest version heading. -->

## 0.3.0

### Minor Changes

- 71c21cb: API responses give every point in time as a pair, `<name>_ts` (microseconds since the Unix epoch) and `<name>_iso` (RFC 3339, six fractional digits, `Z`), in snake_case (#67). `/v1/services` returns `first_seen_ts`/`first_seen_iso`, `last_seen_ts`/`last_seen_iso` and `total_count`, replacing `firstSeen`, `lastSeen` (zone-less text) and `totalCount`. `/v1/traces/{trace_id}` spans return `start_ts`/`start_iso` and `end_ts`/`end_iso` instead of `timestamp` text, and `span_attributes`, `resource_attributes`, `events_json` and `links_json` as JSON rather than strings holding JSON (#59). Alerts return `starts_*` and `ends_*`, ingest keys `created_*`, `last_used_*` and `revoked_*`, and the delivery and storage health `oldest_queued_*` and `last_checkpoint_*`, each replacing an RFC 3339 `*_at` field.
- 57f80d4: Ingest is acknowledged only after its rows are committed. A `200` (OTLP/HTTP) or `OK` (gRPC) now means the rows are stored and survive a restart; a request that cannot be committed gets `503` with `Retry-After: 1` (gRPC `UNAVAILABLE`) and nothing from it is stored. Small commits are inlined into the local DuckLake catalog instead of written as one Parquet file each, so a local install no longer piles up thousands of tiny files.
  
  A failing DuckLake `CHECKPOINT` no longer stops ingest. It is retried after 30 seconds and then less often, falls back to bounded steps when it keeps failing, and runs with at most 2 threads. `/health` reports each project's last checkpoint, failures, data files and inlined rows under `storage`, also exported as `sigiro.storage.*` metrics.
  
  Queued ingest is bounded in bytes (`SIGIRO_INGEST_QUEUE_BYTES`, `SIGIRO_INGEST_PROJECT_QUEUE_BYTES`) and checkpoints run every `SIGIRO_CHECKPOINT_INTERVAL_SECS`. Removed: `SIGIRO_FLUSH_INTERVAL_SECS`, `SIGIRO_FLUSH_ROW_THRESHOLD`, `SIGIRO_FLUSH_BYTE_THRESHOLD`, `SIGIRO_BACKPRESSURE_POLICY` (no more `drop-newest`) and `SIGIRO_MAX_CHECKPOINT_FAILURES`. Log ingest no longer gets `429` while alerts are being evaluated. Idle project writers now release their connection, and shutdown stops every writer within one `SIGIRO_SHUTDOWN_TIMEOUT_SECS` deadline.
- 2b90e85: The schema is now declared in one place with no migrations. A data directory written by an older schema is rejected with an error asking you to delete it, instead of being upgraded.
- 6d899a3: sigiro no longer uses PostgreSQL. `SIGIRO_CATALOG_URL` is removed: every project, self-hosted or hosted, keeps its own DuckLake file catalog (`catalog.ducklake`) and all admin state (instance status, alerts, ingest keys) lives in `admin.sqlite` in the data directory. Hosted mode is now selected by the Better Auth settings (`SIGIRO_AUTH_ISSUER`, `SIGIRO_AUTH_AUDIENCE`, `SIGIRO_AUTH_JWKS_URL`) and keeps tenants under `SIGIRO_HOSTED_DATA_DIR/tenants/`. `SIGIRO_S3_*` no longer needs a catalog URL, so a self-hosted install can keep its Parquet in S3 too. A hosted deployment that used a PostgreSQL catalog starts with empty tenant catalogs and must recreate its ingest keys.
- dc65dd8: `SIGIRO_DUCKDB_TOTAL_MEMORY_LIMIT` caps the DuckDB memory of all open projects together, defaulting to half of the machine's memory (or of the cgroup limit). The server keeps at most that budget divided by `SIGIRO_DUCKDB_MEMORY_LIMIT` projects open at once, closing idle ones first, instead of up to 100 regardless of memory.
- 37ede83: The flake now provides a NixOS module, `nixosModules.default`, that runs `sigiro serve` as a hardened systemd service (`services.sigiro`). It binds loopback by default and keeps its data in `/var/lib/sigiro`. Options cover the listen address, the three ports, the firewall and any `SIGIRO_*` setting, and secrets can be loaded from an environment file.
- 2229338: `sigiro query` no longer discovers edges with `tailscale status --json`. List them with `--edge name=host:port` or `SIGIRO_EDGES`.
- 6cfd81b: One SQL policy now decides what every query surface runs: DuckDB's gatekeeper extension (v0.4.5), compiled into `sigiro serve` and into the hosted Workers' DuckDB. `/v1/query` (self-hosted and hosted) and the quack edge behind federated `sigiro query` accept any read-only statement gatekeeper allows over the `sigiro_*` tables: `WITH` and `WITH RECURSIVE`, `DESCRIBE`, `SUMMARIZE`, `PIVOT`, and every function on gatekeeper's reviewed default list (`string_agg`, `list`, `list_distinct`, `json_valid`, `left`, `md5`, `arg_max` and more). The hand-kept sqlparser allowlist is gone. `information_schema`, `pragma_database_size()`, `nvl` and `list_aggregate` are no longer available; use `DESCRIBE <table>` to list columns and `coalesce` for `nvl`. A refused query returns 400 with the rule it broke.
- bdef03c: `/v1/query` turns every DuckDB time type into JSON the same way (#8). Timestamps of any unit (`TIMESTAMP_S`, `_MS`, `_NS`, `TIMESTAMPTZ`) are microseconds since the Unix epoch; an `INTERVAL`, such as `end_timestamp - timestamp`, is microseconds instead of a Rust debug string; a `DATE` is `YYYY-MM-DD` and a `TIME` is `HH:MM:SS.ffffff` instead of raw ticks. `STRUCT` values are JSON objects and `MAP` values lists of `{key, value}`. Hosted `/v1/query` returns timestamps as microseconds too, instead of ISO text.
- 943b1f5: The CLI now keeps its hosted login in a sops file encrypted to your age key (`credentials.sops.json` under the config directory), not the operating-system keychain. Reading the macOS keychain stalled every client command (`status`, `mcp`) by 1.5 to 15 seconds, even against a local server; with no login there is now no delay, and a stored login decrypts in about 20 ms. Logins kept in the keychain are not read any more: install `sops` and an age key, run `sigiro auth login` again, and remove the old entry with `security delete-generic-password -s sigiro -a hosted-oauth` on macOS.
- 0bc2379: Span attribute values of 1 KiB or more (such as GenAI prompts and responses) are now stored once per value per day in a new `sigiro_span_values` table instead of inline in `span_attributes`. Spans keep a `span_attribute_refs` column mapping each moved key to its value's hash, and the trace detail API and dashboard put the values back. SQL queries over `span_attributes` no longer see these large values; join `sigiro_span_values` on the hash to read them.
- 6ecf89d: sigiro is now one self-contained binary. On Linux it is fully static (musl) and runs on any distribution, in an empty container, or offline: every DuckDB extension it uses (ducklake, parquet, json, icu, httpfs, postgres, quack) is compiled in and nothing is downloaded on first start, and HTTPS works without a system CA bundle. Linux release archives are now named `*-unknown-linux-musl`; the installer handles both names. Intel macOS (`x86_64-apple-darwin`) is no longer a release target. `SIGIRO_EXTENSION_DIR` and `SIGIRO_DUCKDB_CACHE_DIR` are gone, as there are no extensions to cache. The API reference built into the binary now describes that binary's API. The container image is now built with Nix for linux/amd64 and linux/arm64 and published as `ghcr.io/akshatagarwl/sigiro`.
- 323d74c: Each project's DuckLake catalog now records a storage format version. sigiro refuses a catalog written in another format, or one that holds telemetry but no version, before it accepts traffic, and the error names the data directory and how to reset it. Data directories written by earlier releases hold telemetry without a version, so move them aside (or delete them) before upgrading.
- 008fb99: Every point in time is stored as a `TIMESTAMP` (#236). `sigiro_spans.end_timestamp`, `sigiro_logs.observed_timestamp` and the metric tables' `start_timestamp` were microsecond `BIGINT`s, so `end_timestamp - timestamp`, or comparing either to `timestamp`, failed without a cast. Lengths of time such as `duration` stay microsecond `BIGINT`s. Bound a query with `TIMESTAMP '…'` or `make_timestamp(<µs>)`. This is storage format 2: move an older data directory aside before starting this release.

### Patch Changes

- 89ab3a9: The CLI's hosted login now lives in `~/.config/sigiro/credentials.sops.json` on every platform. On macOS it was in `~/Library/Application Support/sigiro`, the same directory `sigiro serve` keeps its data in, so clearing the data for a schema upgrade also signed you out. An existing login there is moved on first use.
- c600094: Restoring large span attribute values no longer overflows for a span timestamp in the last representable day.
- 8d58727: Upgrade DuckDB to 2.0.1 and cap DuckLake Parquet row groups at 16MB, so a `CHECKPOINT` that merges large values no longer runs out of memory.
- ce4b81e: Report the server's authentication mode through a public, non-cacheable bootstrap endpoint. Local dashboards bypass hosted sign-in and send no bearer tokens; unavailable backends display a connection error with retry instead of a sign-in prompt. Hide hosted account actions in local mode. Proxy development API requests to the local backend. Default open-mode listeners to loopback on all platforms; network exposure now requires an explicit bind address and perimeter protection.
- c600094: `/v1/query` returns an INTERVAL too long for 64-bit microseconds as exact text, like a large HUGEINT, instead of a wrong number.
- e8c7acb: The NixOS and home-manager modules now set `SIGIRO_ENDPOINT` for login shells, so `sigiro status`, `sigiro healthcheck`, `sigiro mcp` and agents reach the service on its configured port and address. Before, they tried `http://localhost:9999` (or sigiro.com after `sigiro auth login`) and missed a service on any other port. Open a new shell after switching.
- 26d2dfe: `sigiro serve` with `SIGIRO_QUERY_SURFACE=quack` starts again on a local data dir. It used to exit with `failed to read quack's extension_version from duckdb_extensions()`, because the version check ran after the filesystem lockdown (#232).
- 0f3844a: Remove the dashboard service inventory page while retaining service filters and time-window navigation.
- 239cf44: Add `SIGIRO_BIND` to choose the listener address for the HTTP, OTLP/HTTP and OTLP/gRPC listeners outside quack mode. When unset, open mode binds `127.0.0.1` and hosted mode binds every interface. Containers that publish ports need `SIGIRO_BIND=0.0.0.0`, as the quickstart shows.
- 1ddb583: Trace detail no longer hangs on traces whose spans were received more than once. Repeated copies of a span are dropped from the response, and the critical path is computed in linear time and stops at parent cycles.

## 0.2.0

### Breaking changes

- **Pyroscope ingest is removed.** OTLP is now the only way to send profiles:
  `POST /v1development/profiles` over HTTP, or the OTLP profiles service over
  gRPC. See [Send profiles to sigiro](https://sigiro.com/docs/how-to/send-profiles).
  - **Removed routes:** `/`, `/push.v1.PusherService/Push`, `/ingest` and
    `/ingest/pyroscope` no longer accept profiles, on a self-hosted server or
    on hosted sigiro.
  - **Removed decoders:** the `transform_pyroscope_profiles` family in
    `sigiro-segments` and the WASM `decode_pyroscope` export.
  - **Worker WAL:** a hosted ingest cell drops any queued Pyroscope request it
    still holds when it next flushes, and logs it.
- **Self-profiling now uses OTLP.** `SIGIRO_PYROSCOPE_ENDPOINT` is gone.
  - Set `SIGIRO_SELF_PROFILING=true` to profile sigiro's own CPU, and its heap
    when jemalloc profiling is on (`MALLOC_CONF=prof:true,prof_active:true`).
  - Profiles go to `OTEL_EXPORTER_OTLP_PROFILES_ENDPOINT`, else
    `OTEL_EXPORTER_OTLP_ENDPOINT` plus `/v1development/profiles`, else the
    server itself. They are sent with `SIGIRO_OTEL_AUTH_KEY` as the bearer key.
  - The instance status key `pyroscope_status` is now `self_profiling_status`.
    Rows written before the change keep the old key.
