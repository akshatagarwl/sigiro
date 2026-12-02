# Storage design for telemetry at scale (experiment)

Question: which storage design should sigiro use once it runs many tenants at a
high span rate: commit every request to object storage (today's hosted mode,
DuckLake with a Postgres catalog and data inlining off), one
`duckdb_object_storage` database per project, Postgres-inlined DuckLake, or a
tiered design that acknowledges writes on a local store and moves data to
object storage in large files?

Measured on one AMD Ryzen 9 5900X (12 cores, 24 threads), 31 GB RAM, Samsung
970 EVO Plus NVMe (ext4), Linux 6.18, with the DuckDB 2.0.1 CLI (DuckLake
08089b16dc, httpfs f71cfdb4bf, duckdb_object_storage 0.2.1) rather than the
sigiro binary. Object storage is RustFS 1.0.6 on loopback behind toxiproxy,
which adds latency to every request: 40 ms per request (20 ms each way, close
to the ~40 ms time to first byte reported for Cloudflare R2), and 100 ms for
the sensitivity runs. The Postgres 17 catalog is local, with no network round
trip. Rows are synthetic OTLP-like spans (`common.sh`): 18 columns, 8 spans
per trace, 20 services, 200 span names, 1% errors, about 400 bytes of
attribute JSON. Medians of 3 runs unless noted.

## Scripts

Start `env.sh` (RustFS, toxiproxy, Postgres) first; `latency.sh MS` changes
the added latency. Results go to `~/.cache/tel-out`; the raw TSVs behind the
tables below are in `results/` (run the summary SQL from there).

`TEL_TARGET=r2` points every object-store design at a real Cloudflare R2
bucket instead (credentials in `~/.cache/r2-run/r2.env`, or `$TEL_R2_ENV`:
`R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, `R2_ENDPOINT`, `R2_BUCKET`);
Postgres stays local, so `env.sh` is still needed. `LAYOUTS` picks a subset of
`query-matrix.sh`'s layouts. R2 results are in `results/r2/`.

| Script | Measures |
| --- | --- |
| `ingest.sh DESIGN BATCH COMMITS` | commit latency, rows/s, object-store requests, bytes per row |
| `ingest-matrix.sh` | `ingest.sh` over designs × batch sizes × latencies; `ingest-summary.sql` summarises |
| `query-matrix.sh`, `query.sh` | builds one 10M-span hour per layout and runs 7 queries, each in a fresh read-only process; `query-summary.sql` |
| `tenants.sh DESIGN N BATCH COMMITS` | N projects writing at once |
| `retention.sh DESIGN RUN` | delete the oldest half hour, run maintenance, storage reclaimed |
| `crash.sh DESIGN` | SIGKILL a writer mid-ingest; acknowledged rows lost |
| `tiered.sh HOT BATCH CYCLE CYCLES` | the tiered design: local commits, periodic move to S3 DuckLake (or objfs with `COLD=objfs`) |

Designs: `native` (one local DuckDB file), `lake-local` (DuckLake, local
catalog, inlining 1,000 rows: sigiro's local mode), `lake-pg-s3` (DuckLake,
Postgres catalog, Parquet on S3, no inlining: sigiro's hosted mode),
`lake-pg-s3-inline` (the same with rows inlined into Postgres) and `objfs-s3`
(`duckdb_object_storage` on S3).

## Results

### 1. Writes: commit latency and requests (`ingest-summary.sql`, 40 ms per request)

| Design | Batch | p50 ms | p99 ms | rows/s | S3 writes / commit | S3 reads / commit | bytes / row |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| native | 1,000 | 8 | 13 | 112,867 | 0 | 0 | 115 |
| lake-local | 1,000 | 24 | 37 | 40,258 | 0 | 0 | 194 |
| lake-pg-s3-inline | 1,000 | 21 | 39 | 44,803 | 0 | 0 | (in Postgres) |
| lake-pg-s3 | 1,000 | 59 | 67 | 16,784 | 1.0 | 0 | 128 |
| objfs-s3 | 1,000 | 63 | 76 | 15,074 | 1.5 | 1.2 | 940 |
| native | 10,000 | 32 | 235 | 150,981 | 0 | 0 | 175 |
| lake-local | 10,000 | 34 | 41 | 279,590 | 0 | 0 | 131 |
| lake-pg-s3 | 10,000 | 130 | 140 | 76,707 | 1.0 | 0 | 118 |
| objfs-s3 | 10,000 | 112 | 478 | 57,882 | 2.3 | 2.3 | 1,061 |
| lake-local | 100,000 | 234 | 239 | 441,306 | 0 | 0 | 121 |
| lake-pg-s3 | 100,000 | 519 | 544 | 189,538 | 4.0 | 0 | 117 |
| objfs-s3 | 100,000 | 512 | 538 | 191,608 | 6.3 | 6.9 | 206 |
| lake-pg-s3 | 1,000,000 | 2,246 | 2,246 | 448,632 | 11.0 | 0 | 117 |

- A commit to object storage costs at least one round trip plus the upload:
  59 ms at 1,000 rows, rising to 120 ms when a request takes 100 ms. Local
  commits do not depend on the object store at all (8–34 ms).
- Every commit to object storage is at least one PUT. objfs also reads on
  commit and writes about 8 times the final bytes for small commits (940–1,061
  bytes per row before SlateDB's garbage collection, against 117 for Parquet).
- The DuckLake commit latency did not grow over 1,000 snapshots (p50 128 ms,
  p99 140 ms through a 10M-row build).
- Rows inlined into Postgres take 651 bytes each there (1M rows: 651 MB),
  5.6 times their Parquet size, and a writer tops out at 63,000–74,000 rows/s
  with 10k–100k-row batches (inlining limit raised to 10M). Inlining only pays
  for small commits.
- native's p99 at 10k-row batches (235 ms) is DuckDB's automatic checkpoint.

### 2. Reads: one 10M-span hour, fresh read-only process per query (`query-summary.sql`)

Cells: attach ms + query ms, object-store GETs, MB read.

| Query | native | lake-local | lake, 1M-span files | lake, 1,000 files compacted | lake, 1,000 × 10k-span files | objfs |
| --- | --- | --- | --- | --- | --- | --- |
| last 5 min by service | 0+3 | 3+30 | 48+128, 17 GET, 5 MB | 48+126, 17, 5 MB | 48+157, 84, 99 MB | 843+307, 34, 7 MB |
| trace, 2-min window | 0+3 | 3+30 | 53+163, 8, 0 MB | 47+167, 7, 2 MB | 47+112, 34, 40 MB | 846+307, 35, 7 MB |
| trace, whole hour | 0+12 | 3+90 | 50+334, 95, 3 MB | 48+300, 86, 4 MB | 45+1,104, 1,000, 1,182 MB | 844+514, 410, 105 MB |
| errors of a service | 0+3 | 3+71 | 50+267, 129, 15 MB | 49+262, 81, 9 MB | 47+1,122, 1,000, 1,182 MB | 847+485, 394, 101 MB |
| p99 by span name | 0+33 | 3+123 | 48+244, 190, 59 MB | 47+263, 167, 59 MB | 47+1,174, 1,000, 1,182 MB | 844+468, 420, 108 MB |
| attribute substring | 0+133 | 3+369 | 46+1,240, 340, 626 MB | 47+1,290, 327, 626 MB | 48+1,357, 1,000, 1,182 MB | 843+1,350, 243, 688 MB |
| count(*) | 0+1 | 3+22 | 46+29 | 47+30 | 48+31 | 845+1 |

- Small files are the expensive layout: one GET per file and the whole file
  read, so every scan reads 1.2 GB where large files read 3–60 MB, and takes
  4–5 times as long.
- Compaction fixes it: `ducklake_merge_adjacent_files` turned 1,000 files into
  3 in 7.1 s (1,000 GETs, 82 PUTs), after which queries match the large-file
  layout.
- objfs pays 0.84 s to attach in every new process, before any query.
- Local stores answer in 3–133 ms, 10–40 times faster than object storage.

### 3. Many projects at once (`tenants.sh`, 1,000-row batches, 30 commits each)

| Design | 1 | 8 | 32 | 64 projects (total rows/s) |
| --- | ---: | ---: | ---: | ---: |
| lake-pg-s3 | 14,370 | 88,853 | 214,979 | 213,701 |
| lake-pg-s3-inline | 30,752 | 156,478 | 206,100 | 156,685 |
| objfs-s3 | 4,504 | 32,189 | 52,971 | 64,407 |
| lake-local | 24,771 | 138,386 | 245,427 | 265,637 |

All four flatten past 32 writers, including `lake-local`, which shares
nothing, so the limit here is this machine's CPU, not the shared Postgres
catalog (up to about 210 DuckLake commits per second with no errors). Rows
include process start and attach, which is why objfs (0.8 s per attach) is
lowest.

### 4. Retention: delete the oldest 30 minutes (`retention.sh`)

| Layout | delete ms | maintenance ms | PUTs | stored before → after |
| --- | ---: | ---: | ---: | --- |
| lake, 1M-span files | 933 | 218 | 0 | 1,173 → 586 MB |
| lake, compacted | 1,188 | 147 | 1 | 1,212 → 664 MB |
| lake-local | 448 | 109 | 0 | 1,186 → 597 MB |
| native | 25 | (checkpoint) | 0 | 983 → 983 MB |
| objfs | 605 | (checkpoint) | 12 | 2,786 → 2,787 MB |

DuckLake drops whole files that fall inside the deleted range, without
rewriting anything, and storage comes back at once. A DuckDB file (native, or
objfs, which stores a DuckDB file) never shrinks: freed blocks are only reused
by later writes, so storage stays at its peak. The earlier objfs `checks.sh`
saw the same after garbage collection.

### 5. Crashes (`crash.sh`, SIGKILL mid-ingest, 3 runs each)

No acknowledged row was lost by any design. Reopening took 35–174 ms locally
and 3.2–3.3 s for objfs. A local store survives a process crash, not the loss
of its disk; only the object-store designs survive that.

### 6. The tiered design (`tiered.sh`)

Acknowledge each batch after a local commit; every cycle, move the cycle's rows
into the S3 DuckLake as one sorted file. A cycle of 600 batches of 1,000 spans
is one minute at 10,000 spans/s.

Ranges over runs; 5 moves per run.

| Hot store | Batch | Cycle | ack p50 ms | ack p99 ms | move p50 ms | PUTs / move | runs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| native | 1,000 | 600 | 8 | 117–119 | 569–581 | 5 | 2 |
| native | 10,000 | 60 | 30 | 644–651 | 569–581 | 5 | 2 |
| lake-local | 1,000 | 600 | 25 | 222–224 | 5,725–5,883 | 5 | 3 |
| lake-local | 10,000 | 60 | 34–35 | 43–45 | 656–689 | 5 | 3 |

native's ack p99 (117–651 ms) is DuckDB's automatic checkpoint again; a hot
store needs it tuned or moved off the ack path.

A minute of spans (600,000 rows, about 70 MB) moves in 0.6 s with 5 PUTs (one
multipart upload) against 600 PUTs for committing each batch to S3, and the
result is the large-file layout of table 2. Moving 600 commits of inlined rows
out of a local DuckLake takes 10 times longer (5.8 s) than out of a DuckDB
file. DuckDB cannot write two attached databases in one transaction, so the
move is two commits; the flusher has to record the moved range in the cold
commit and drop it from the hot store after a crash between the two.

### 7. On real Cloudflare R2 (`TEL_TARGET=r2`, `results/r2/`)

The same scripts against a fresh R2 bucket (Standard class, location hint
APAC), from the same machine on a home connection in Delhi (Cloudflare edge
`DEL`, 35–47 ms TCP connect). Postgres stays local. The link moved about
4 MB/s up (97.5 MB in a 12-part multipart upload: about 23 s) and 9 MB/s down,
so large transfers below measure this link; small requests measure R2.

One request on a warm connection (`probe.csv`, 40 each, 1-row Parquet):

| Request | p50 ms | p90 ms | p99 ms |
| --- | ---: | ---: | ---: |
| PUT | 497 | 572 | 643 |
| GET | 282 | 464 | 564 |
| HEAD | 216 | 232 | 240 |

A write takes 12 times the 40 ms simulated in tables 1–6, and a read 5–7
times.

Writes (`ingest-summary.sql`, 3 runs):

| Design | Batch | p50 ms | p99 ms | rows/s | S3 writes / commit | S3 reads / commit |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| lake-pg-s3-inline | 1,000 | 20 | 26 | 46,253 | 0 | 0 |
| lake-pg-s3 | 1,000 | 549 | 795 | 1,733 | 1.0 | 0 |
| objfs-s3 | 1,000 | 679 | 1,503 | 1,323 | 1.5 | 3.4 |
| lake-pg-s3 | 10,000 | 790 | 1,277 | 11,072 | 1.0 | 0 |
| objfs-s3 | 10,000 | 3,498 | 9,215 | 2,199 | 2.3 | 16.1 |
| lake-pg-s3 | 100,000 | 6,951 | 7,780 | 14,202 | 4.0 | 0 |
| objfs-s3 | 100,000 | 6,824 | 9,212 | 10,498 | 6.3 | 35.5 |
| lake-pg-s3 | 1,000,000 | 49,817 | 49,817 | 19,858 | 16.0 | 0 |
| objfs-s3 | 1,000,000 | 67,223 | 67,223 | 14,448 | 11.0 | 238.0 |

Building the 10M-span hours for the reads: 1,000 commits of 10,000 spans to
DuckLake had p50 776 ms and p99 4,033 ms; 100 commits of 100,000 spans to
objfs had p50 7.1 s and p99 49 s.

Reads (`query-summary.sql`; attach ms + query ms, GETs, MB read; medians of
3, of 1 for the 1,000-file layout):

| Query | lake, 1M-span files | lake, 1,000 files compacted | lake, 1,000 × 10k-span files | objfs |
| --- | --- | --- | --- | --- |
| last 5 min by service | 50+1,305, 17 GET, 5 MB | 47+1,302, 17, 5 MB | 48+13,870, 84 | 5,015+2,333, 33, 7 MB |
| trace, 2-min window | 47+801, 8, 0 MB | 47+892, 7, 2 MB | 46+5,530, 34 | 4,757+2,080, 34, 7 MB |
| trace, whole hour | 47+1,687, 94, 3 MB | 46+1,643, 86, 4 MB | 47+142,996, 1,000 | 4,894+13,780, 414, 105 MB |
| errors of a service | 47+7,646, 310, 44 MB | 48+4,290, 127, 21 MB | 55+141,840, 1,000 | 4,732+13,252, 397, 100 MB |
| p99 by span name | 46+9,374, 190, 59 MB | 50+8,251, 167, 59 MB | 50+143,563, 1,000 | 4,777+13,283, 419, 106 MB |
| attribute substring | 47+71,319, 340, 626 MB | 46+78,944, 327, 626 MB | 46+146,276, 1,000 | 4,919+86,459, 261, 686 MB |
| count(*) | 45+28 | 47+30 | 46+30 | 4,678+1 |

The 1,000-file run did not record bytes (R2 capitalises `Content-Length`;
`query.sh` now reads both); the simulated run read 1,182 MB per scan.
Compacting it on R2 (`ducklake_merge_adjacent_files`, expire, cleanup) took
260 s, 1,000 GETs and 146 PUTs, and left 3 files.

Tiered (`tiered.sh`, native hot store, cold DuckLake on R2; 2 runs of 3
moves):

| Batch | Cycle | ack p50 ms | ack p99 ms | move p50 ms | PUTs / move |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 600 | 8 | 114–117 | 9,164–22,153 | 9 |
| 10,000 | 60 | 30 | 638–660 | 17,719–25,787 | 9 |

What changes on R2:

- Per-request commits are about 10 times slower than simulated: 0.55 s per
  1,000-span commit to DuckLake and 0.68 s to objfs at p50, so a writer that
  waits on R2 manages 1,300–1,700 rows/s at small batches. objfs's tail is
  worse still (p99 9.2 s at 10,000 rows, 49 s at 100,000 during the build).
- File count dominates reads. On 1,000 small files every scan takes about
  142 s against 1.6–9.4 s for the same hour in large files (15–90 times
  slower; 4–5 times in the simulation). Only the zone-map-pruned queries stay
  under 15 s.
- objfs needs about 4.7–5.0 s to attach in every new process (0.84 s
  simulated).
- Inlining into Postgres does not touch R2, so its 20 ms ack is unchanged.
- Tiered acks stay local (8–30 ms p50). A minute of spans (600,000 rows)
  reaches R2 in 9–26 s with 9 PUTs, inside the 60 s cycle even over this
  4 MB/s link.

The conclusion below holds, with a wider margin: R2 makes per-request
commits about 10 times slower and small files 15–90 times slower to scan.

### 8. objfs as the cold tier on R2 (`COLD=objfs tiered.sh`, `results/r2/cold*.tsv`)

The same tiered writer (native hot store, acks local), but each move goes into
one objfs database instead of DuckLake. 3 interleaved runs per cold store of
5 moves × 100,000 spans (500,000 in all), then `query.sh` on the result in
fresh processes:

| Cold store | ack p50 / p99 ms | move p50 ms (3 runs) | PUTs / move | objects | MB on R2 |
| --- | ---: | ---: | ---: | ---: | ---: |
| DuckLake | 8 / 61–63 | 6,385, 7,317, 23,072 | 2 | 5 | 58.8 |
| objfs | 7–8 / 62–73 | 5,941, 6,025, 36,472 | 3 | 28 | 52.5 |

| Query (median of 3, ms) | DuckLake attach + query | objfs attach + query |
| --- | ---: | ---: |
| last 5 min by service | 47 + 1,483 | 4,684 + 784 |
| trace, whole set | 49 + 853 | 3,817 + 1,510 |
| trace, 2-min window | 46 + 586 | 3,926 + 756 |
| errors of a service | 56 + 1,145 | 4,094 + 1,216 |
| p99 by span name | 51 + 1,679 | 3,793 + 1,610 |
| attribute substring | 44 + 4,899 | 3,801 + 4,786 |
| count(*) | 47 + 28 | 3,786 + 0 |

- Behind a local WAL, objfs writes as well as DuckLake: the same acks, 3
  PUTs per move against 2, and 11% fewer bytes. The 940 B/row of table 1 came
  from small commits; 100,000-row commits store about 105 B/row. Move times
  follow the home uplink (6–36 s for the same 100,000 rows), not the store.
- On 500,000 rows queries run about as fast as DuckLake, but every fresh
  process pays 3.8–4.7 s to attach. A long-lived reader avoids that only by
  staying attached, and then never sees new data (the multi-node section of
  `experiments/objfs/README.md`); it must re-attach to refresh.
- At 10M rows the gap opens. The objfs layout of section 7 was built the same
  way (100 commits of 100,000 rows). Against DuckLake with 1M-span files, the
  whole-hour trace took 13.8 s and 414 GETs against 1.7 s and 94 GETs (8×),
  and errors and p99 took 1.4–1.7× as long.
- Not changed by the WAL: retention only frees space after SlateDB's garbage
  collection (section 4 and `experiments/objfs`), one writer per database
  (a second fences the first), and no WASM build.

So WAL+objfs fixes ack latency and write cost, but keeps the attach cost and
slower reads at scale. It would save writing a manifest and compaction, at
the cost of reads.

## Cost at scale

Cloudflare R2 list prices: $0.015 per GB-month, Class A (PUT, LIST,
multipart) $4.50 per million, Class B (GET, HEAD) $0.36 per million, deletes
free. Example: 1,000 projects, 100,000 spans/s in total, 30 days kept, 117
bytes per span (table 1) = 30 TB stored, $455 a month in every design.

| Design | Object writes a month | Class A cost a month |
| --- | ---: | ---: |
| Commit every second per project to S3 (today's hosted mode) | 2.6 billion | $11,664 |
| The same with 10-second group commits | 259 million | $1,166 |
| objfs, a commit a second per project (1.5 writes each, plus 1.2 reads) | 3.9 billion | $17,496 + $1,120 reads |
| Tiered, one file per project per minute | 43 million | $194 |
| Tiered, one file per node per minute with all its projects (10 nodes, 5 PUTs per 70 MB multipart file) | 2.2 million | $10 |

Committing to S3 per request makes the bill grow with projects × commit rate
rather than with data. The Postgres catalog grows the same way: 86,400 data
files per project per day before compaction, against 1,440 for the tiered
design.

## What this shows

| Measure | Commit to S3 | objfs | Postgres inlining | Tiered |
| --- | --- | --- | --- | --- |
| Ack latency | 59–130 ms simulated, 0.55–0.79 s on R2 | 63–112 ms simulated, 0.68–3.5 s on R2 | 20–21 ms at ≤1k rows | 8–35 ms, local |
| Writer throughput | 17k–190k rows/s | 15k–190k rows/s | ≤74k rows/s | 113k–441k rows/s |
| Object writes | per commit | 1.5–11 per commit, 8× bytes | none until flush | per flush (5 per minute) |
| Query layout | small files until compacted | DuckDB file, 0.84 s attach | 0.4–0.85 s per 1M inlined rows | large files |
| Retention | file drops | never shrinks | file drops after flush | file drops |
| Freshness for other nodes | immediate | up to 10 s | immediate | flush interval, or ask the owner |
| Survives disk loss | yes | yes | yes | up to one flush interval at risk |
| Cost at 1,000 projects | $11.7k/month in PUTs | $18.6k/month | Postgres at 651 B/row | $10–194/month |

**Conclusion: tiered.** Each ingest node owns a set of projects (a lease per
project), acknowledges requests after a group commit to a local DuckDB store,
and every minute (or 128 MB) writes each project's rows to object storage as
one sorted Parquet file registered in the shared DuckLake (Postgres catalog).
Queries read cold data from DuckLake on any node and the last minute from the
owning node over quack, split at the moved range. Retention drops day
partitions; compaction merges a day's files. This keeps local mode as it is
(it already is the hot half) and changes hosted mode from a PUT per commit to
a PUT per flush.

Rejected:

- **Commit to S3 per request** (hosted mode today): every ack waits on the
  object store, cost scales with projects × commit rate, and queries read small
  files until compaction runs. Fine for a few projects.
- **objfs**: slowest writes on S3, 8× write amplification, 0.84 s attach per
  process, storage that never shrinks after retention, a single writer that
  fences others, readers that stay stale while attached, and no WASM build.
  As the cold tier behind a local WAL (section 8) its writes match DuckLake,
  but the 3.8–4.7 s attach on R2 and slower reads at 10M rows (trace 8×)
  remain.
- **Postgres inlining as the hot tier**: 5.6× the bytes, a 74k rows/s ceiling
  per writer, and scans of inlined rows run through Postgres. Worth keeping
  for tiny projects only.

The tiered design's costs: one node holds up to a minute of acknowledged data
on its own disk (replicate the hot store to a second node, or let a project
ask for acknowledge-after-flush), the query layer must merge hot and cold, and
project ownership needs leases and handover.

## Not covered

1. R2 from inside a cloud region: section 7 ran on a home link in Delhi
   against an APAC bucket, so it includes distance and a 4 MB/s uplink; a
   server near the bucket should see lower per-request times and much faster
   large transfers. AWS S3 and S3 Express are not measured.
2. A remote, managed Postgres: every DuckLake commit makes several round
   trips, each adding about 1 ms in the same region.
3. More than one machine: the many-projects test is limited by this
   machine's CPU.
4. Real spans: the synthetic attributes may compress better or worse.
5. The tiered parts that need code: the hot/cold query merge, leases and
   handover, hot-store replication, and shared multi-project files (their
   query cost per project is unmeasured).
6. The sigiro binary itself (its group commit, schema and policy layer).
