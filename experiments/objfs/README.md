# duckdb_object_storage against DuckLake (experiment)

**Question:** could the `duckdb_object_storage` community extension
([dentiny/duckdb-object-storage](https://github.com/dentiny/duckdb-object-storage),
v0.2.1) replace DuckLake as sigiro's storage? It stores a normal DuckDB
database in SlateDB, on local disk or in S3, through `ATTACH
'duckdb_objfs://…'`. The author's
[benchmark](https://github.com/dentiny/duckdb-object-storage/blob/main/benchmark.md)
reports local writes at 0.19× native DuckDB, so speed was the first thing to
check. The workload here is shaped like sigiro's ingest: many small
autocommitted inserts.

Nothing here touches sigiro's code. All runs use the official DuckDB 2.0.1 CLI
(the version sigiro pins) with the community builds of
`duckdb_object_storage` 0.2.1, `ducklake` 08089b16dc and `httpfs` f71cfdb4bf.

## Scripts

| Script | What it does |
| --- | --- |
| [`duckdb.sh`](duckdb.sh) | Downloads the DuckDB 2.0.1 CLI once (sha256-pinned) and prints its path. nixpkgs has 1.5.5, which the extension doesn't support, and duckdb-static has no CLI. On NixOS the binary needs nix-ld. |
| [`rustfs.sh`](rustfs.sh) | Runs a throwaway RustFS on `127.0.0.1:39930` with the bucket `objfs-bench`. |
| [`bench.sh`](bench.sh) | Runs one target and workload and prints one TSV row. |
| [`matrix.sh`](matrix.sh) | Runs every target and workload `REPS` times (default 3). |
| [`summary.sql`](summary.sql) | Takes medians from `results.tsv`. |
| [`checks.sh`](checks.sh) | Checks space reclamation, retention, a second writer and the filesystem lockdown. |
| [`multinode.sh`](multinode.sh) | Runs separate processes against one S3 bucket, the way separate nodes would: reader lag, writer takeover, many projects in one reader, and quack. |

Targets:

- `native`: a plain `.duckdb` file.
- `ducklake`: DuckLake with a local DuckDB catalog, local data and
  `data_inlining_row_limit` 1000. This is sigiro's local mode.
- `objfs`: `duckdb_object_storage` on local disk.
- `ducklake-s3`: DuckLake with a local catalog, data in S3 and inlining 1000.
- `objfs-s3`: `duckdb_object_storage` on S3.

Workloads:

- **Small:** 1,000 autocommitted `INSERT … SELECT … FROM range(rows)` of
  log-shaped rows, followed by `CHECKPOINT`. A fresh process then reopens the
  database and counts the rows. That count matched for every run.
- **Bulk:** one `CREATE TABLE AS` of 10M rows plus `CHECKPOINT`, the same kind
  of write as the extension's own benchmark.

Run it like this:

```sh
./rustfs.sh &        # for the -s3 targets
./matrix.sh results.tsv
duckdb -c ".read summary.sql"
IDLE=960 ./checks.sh
```

## Results

The runs used an AMD Ryzen 9 5900X (24 threads) with an NVMe SSD (Samsung 970
EVO Plus, ext4) on Linux 6.18. RustFS ran on loopback, so the `-s3` rows
contain no real network latency. The numbers are medians of 3 runs; the raw
rows are in [`results.tsv`](results.tsv). The DuckDB timer reports whole
milliseconds.

| Workload | Target | p50 ms/commit | p99 ms | rows/s | × native | Files | MB on disk |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 × 1 row | native | 3 | 6 | 302 | 1.00 | 1 | 0.5 |
| | ducklake | 9 | 12 | 113 | 0.37 | 2 | 4.0 |
| | objfs | 4 | 7 | 245 | 0.81 | 1,026 | 113.6 |
| | ducklake-s3 | 9 | 12 | 113 | 0.37 | 2 | 4.0 |
| | objfs-s3 | 10 | 22 | 96 | 0.32 | 1,026 | 113.6 |
| 1,000 × 100 rows | native | 4 | 7 | 26,295 | 1.00 | 1 | 0.8 |
| | ducklake | 9 | 13 | 10,688 | 0.41 | 2 | 4.4 |
| | objfs | 4 | 7 | 24,260 | 0.92 | 1,028 | 145.8 |
| | ducklake-s3 | 9 | 17 | 10,174 | 0.39 | 2 | 4.4 |
| | objfs-s3 | 14 | 39 | 6,601 | 0.25 | 1,028 | 145.8 |
| 1,000 × 5,000 rows | native | 10 | 44 | 474,699 | 1.00 | 1 | 33.0 |
| | ducklake | 15 | 19 | 329,837 | 0.69 | 1,002 | 128.7 |
| | objfs | 11 | 50 | 423,119 | 0.89 | 1,083 | 615.2 |
| | ducklake-s3 | 28 | 56 | 167,403 | 0.35 | 1,002 | 128.7 |
| | objfs-s3 | 31 | 91 | 144,283 | 0.30 | 1,089 | 649.4 |
| bulk 10M rows | native | | | 1,828,488 | 1.00 | 1 | 147.1 |
| | ducklake | | | 2,636,436 | 1.44 | 2 | 165.8 |
| | objfs | | | 1,774,938 | 0.97 | 27 | 294.5 |
| | ducklake-s3 | | | 2,849,003 | 1.56 | 2 | 165.8 |
| | objfs-s3 | | | 1,711,157 | 0.94 | 27 | 294.5 |

In the `-s3` rows, files and MB count the local catalog plus the S3 objects.

The `checks.sh` run with `IDLE=960`:

| Check | Result |
| --- | --- |
| Space, 1,000 × 100-row commits with the database left open | 1,011 files, 128 MiB from 0 to 300 s. At 600 s, 480 files and 63 MiB (SlateDB's GC runs every 10 min and deletes files older than 5 min). At 960 s, 487 files and 64 MiB. |
| Space, after reopening and `CHECKPOINT` | 21 files, 2.7 MiB |
| Retention: `DELETE` every row, then `CHECKPOINT` | 36 files, 4.0 MiB. Nothing was freed right away, and still nothing after 60 s open (44 files). |
| A second process attaches while the first is open | The second attach and insert succeed. The first process's next commit then fails with `slatedb error (permanent) … detected newer DB client`. The newest writer wins. No acknowledged rows were lost (200 = one insert from each process). |
| Lockdown: attach, then `enable_external_access = false` | Writes and `CHECKPOINT` still work. |
| Lockdown: lock first, then attach | Refused, unless `allowed_paths` lists the database, `….wal` and `….wal.checkpoint`. Then it works, and `read_csv('/etc/passwd')` is still refused. |

## What this shows

1. **0.19× doesn't reproduce here.** Bulk writes run at 0.97× native, and small
   local commits at 0.81–0.92×. The author measured on an M4 Mac with DuckDB
   1.5.5 and TPC-H SF10 `lineitem`, so the gap may come from the platform, the
   filesystem or the data. This experiment didn't isolate the cause.
2. **For local mode, it adds nothing over a plain `.duckdb` file.** Its speed
   is close to native, but it writes one SlateDB SST per commit. That is
   110–150 KB per small commit, and 19–230× the bytes of a native file until
   GC catches up, which takes 5–15 minutes. The commit files from #228 come
   back as SSTs, though they are opened per read and not held open. A native
   file is just as fast and stays small.
3. **Against sigiro's current local mode (DuckLake), both are about 2× faster
   per small commit:** 4 ms versus 9 ms at p50. Most of the gain comes from
   dropping DuckLake, not from adopting objfs.
4. **On S3, objfs pays an object-store write on every commit.** Even on
   loopback RustFS that is 10–31 ms p50 and 22–91 ms p99. DuckLake with a
   local catalog inlines small commits and touches S3 only at checkpoint, so
   it commits in 9 ms. On real S3 or R2, objfs commits would cost a PUT round
   trip each (tens of milliseconds or more). This wasn't measured.
5. **Safety:** a second writer isn't refused, but it fences the first, so a
   stale process fails its commits instead of corrupting data. sigiro's
   lockdown can be kept with three `allowed_paths` entries per database.
6. **Not covered:** real S3/R2 latency, long-running retention and disk use under a sustained
   soak, and memory use (512 MiB block cache plus 128 MiB metadata cache by
   default, per filesystem). The hosted Worker can't use objfs either, since
   there's no WASM build, so `/v1/query` on R2 still needs Parquet.

**Conclusion:** objfs doesn't simplify local mode, where a plain DuckDB file
would. In S3 mode it would replace DuckLake's catalog and Parquet with one
store, but every acknowledged write would then wait on the object store.
Deciding on S3 mode needs one more measurement: commit latency against real
R2 from the deployment region.

## Multi-node (`multinode.sh`)

**Question:** can several sigiro nodes share one bucket, with one writer per
project and readers on other nodes, and how does that fit with federation?
Every check runs separate DuckDB processes against loopback RustFS, the same
setup as above. Raw outputs stay in `~/.cache/objfs-run/multinode/`.

```sh
./rustfs.sh &
./multinode.sh lag 0         # DUR=120 for the longer runs below
./multinode.sh lag 2         # writer checkpoints every 2 s
./multinode.sh takeover
./multinode.sh fanout 50
./multinode.sh quack
```

| Check | Result |
| --- | --- |
| Reader lag: writer commits every 100 ms; a reader in another process re-attaches `READ_ONLY` and polls each second | Age of the newest visible row: p50 5.0–5.1 s, p90 9.0–9.1 s, max 10.1 s. Same with checkpoints every 2 s or 10 s, and without them. 5 runs, 478 polls. This is SlateDB's 10 s manifest poll. |
| Reader that stays attached | Never sees a new row: the count stayed at what it was at `ATTACH` (lag grew to 118 s in a 120 s run). A reader must re-attach to see new data. |
| Reader during writer checkpoints | 1 of 299 re-attaches with checkpoints running failed with `Data Corruption Error: Failure while replaying WAL file "duckdb_objfs://p.db.wal": Corrupt WAL file … checksum … does not match`. The next poll worked. Not seen in 240 polls with checkpoints every 2 s, so it's rare, but readers need a retry. Cause not investigated. |
| Takeover: A commits every 50 ms; after 10 s, B attaches read-write | 3 runs. B's attach saw every row A had acknowledged (191, 193, 193). A's next commit failed with `detected newer DB client`, then every statement failed with `database has been invalidated`, so A stops instead of carrying on. A fresh reader found exactly A's acknowledged rows plus B's 100 rows. No acknowledged row was lost, and A's failed commit was not stored. 2–6 of A's commits were acknowledged after B started attaching, but before B finished, and B saw all of them. |
| Fan-out: one new process attaches N projects of 100,000 rows `READ_ONLY` and queries them with `UNION ALL` | N=1: attach 0.02 s, 92 MB RSS. N=10: 0.15 s, 115 MB. N=50: 0.82 s (about 16 ms each, attached one after another), 187 MB, count/avg over 5M rows 0.03 s, a filtered `GROUP BY` 0.01 s. Each attach made about 31 object-store requests (13 reads, 16 stats, 1 list, 1 write). The write is SlateDB's reader checkpoint in the project's manifest. |
| Quack over objfs: a process attaches a project `READ_ONLY` and runs `quack_serve`; a plain DuckDB client calls `quack_query` | Works. A filtered `GROUP BY` over 1M rows came back in 28 ms and matched the same query run directly. Streaming all 1M rows took 70 ms. The SQL runs on the server, so filters run where the data is. |

### What this shows for federation

1. **Shared bucket: no federation layer needed.** Any node can attach any
   number of projects read-only and run ordinary SQL across them (`UNION ALL`,
   joins, any `GROUP BY`), without `src/federate.rs`'s grammar limits or the
   partial-aggregate folding. The costs are freshness and attach time:
   results are up to 10 s old, and each query has to re-attach (about 31
   requests per project; 16 ms each on loopback, likely tens of milliseconds
   per request on R2, unmeasured).
2. **One writer per project needs a lease.** objfs doesn't refuse a second
   writer, it fences the first one. In these runs that was safe: no
   acknowledged write was lost and the old writer stopped. sigiro would still
   need a lease (for example a conditional-write object per project) so that
   two nodes don't keep taking the project from each other.
3. **Edges with their own data keep quack.** quack serves an objfs database
   the same way it serves DuckLake, so `sigiro query` keeps working for edges
   that don't share a bucket.
4. **dentiny's other projects.** Duckherder
   ([duckdb-distributed-execution](https://github.com/dentiny/duckdb-distributed-execution))
   plans the same layout (one writer, read-only workers on object storage),
   but its README calls it experimental: no auth or retries, only
   single-table scans run on workers, `AVG` "can be incorrect", and snapshot
   coordination is unfinished. It isn't used here. `duckdb_objfs_io_stats()`
   already counts object-store requests, so `observefs` wasn't needed.
   `cache_prewarm` and `query_condition_cache` have 2.0.1 builds and could
   help readers later; they weren't tested.
5. **Not covered:** R2 latency for attaches and commits, readers under
   sustained write load, a reader attached while GC deletes files it holds,
   and lease handover after a writer crash.
