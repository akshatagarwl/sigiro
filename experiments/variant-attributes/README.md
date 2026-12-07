# Span attributes as VARIANT: spike

Question: can DuckDB's auto-shredded `VARIANT` replace `span_attributes VARCHAR`
(JSON text), so that any producer's keys become fast columns without sigiro
knowing them?

Run: `./run.sh "<data dir>/default/catalog.ducklake.files/main/sigiro_spans" 2000000`.

## Setup

- DuckDB 2.0.1, the version sigiro links (`SELECT version()` through `/v1/query`).
- 2,000,000 spans sampled from a real local sigiro (11.3M spans, 13 services).
  Keys range from common (`gen_ai.tool.name`, 97% of spans) to rare
  (`gen_ai.usage.input_tokens`, 0.6%).
- Three Parquet layouts, zstd: A is JSON text (today), B is `VARIANT`, C is JSON
  plus five promoted typed columns.

## Results

Best of three runs, wall time on 8 threads.

| Query | A JSON | B VARIANT | C promoted |
|---|---|---|---|
| Q1 count per tool (common key) | 0.055 s | 0.79 s | 0.003 s |
| Q2 p95 tool time per tool | 0.118 s | 1.64 s | 0.012 s |
| Q3 filter on a 3% key | 0.048 s | 0.80 s | 0.002 s |
| Q4 tokens per model (rare keys) | 0.065 s | 1.32 s | 0.002 s |
| File size | 4.3 MB | 4.6 MB | 4.4 MB |

The sample has only 24,844 distinct attribute strings, which helps JSON because
DuckDB extracts once per dictionary entry. With a unique `req.id` added to every
row (no repeats), JSON took 0.18-0.22 s and VARIANT 0.83-0.94 s, at 50.0 MB and
45.8 MB.

## Findings

1. DuckDB shreds as promised. The Parquet writer and DuckLake both produced typed
   per-key columns (30 in the DuckLake file), and the projection is pushed down
   to `span_attributes.<key>`.
2. Reading a shredded key is still 4-20x slower than parsing JSON text in 2.0.1:
   the scan rebuilds a VARIANT value per row before the cast.
3. Keys with dots work as literal keys (`span_attributes."gen_ai.tool.name"`).
4. sigiro's Rust client cannot return a VARIANT column (`decoding Variant columns
   is not supported`), so `SELECT *` would break unless the server casts it.
5. Typed columns are 20-40x faster than JSON. The win is promotion, not the
   container type.

## Why VARIANT is slow: profile

`profile.sql` splits the cost (single thread, 2M rows, best of two):

| Step | Time |
|---|---|
| JSON text baseline, group by tool | 0.16 s |
| `count(span_attributes)`, the whole VARIANT | 1.60 s |
| `count(span_attributes."gen_ai.tool.name")`, one shredded key | 1.69 s |
| Same key without the one `{}` row | 1.69 s |
| Plus `::VARCHAR` cast | 1.75 s |
| Plus `::JSON::VARCHAR` cast | 1.99 s |
| A rare key (0.6% of rows) | 1.87 s |

Reading one shredded key costs as much as reading the whole column. The
cast adds little, so duckdb#27190 (slow `VARIANT -> VARCHAR`) is not the cause
here, and neither are `{}` rows. The key is shredded in all 17 row groups
(`typed_value` with 69,155 nulls; its fallback `value` is all null).

A macOS `sample` of the scan shows where the time goes:
`VariantColumnReader::Read` calls `VariantColumnReader::Convert`, which rebuilds
the full VARIANT from every shredded column (`VariantNode::ResolveShredded`,
`ShreddedLeftoverSource::EmitNode`, `VariantBuilder`, object-key sorting and
malloc). Only then does `VariantUtils::VariantExtract` pick the one key. The
projection reaches the reader, but the reader does not prune to the key's
leaves.

Known upstream:

- duckdb#29272 (filed from sigiro's span data) reports the same whole-VARIANT
  read for a shredded field. A build of duckdb#28272 fixed both of its cases,
  so it was closed in favour of that PR.
- duckdb#28272, "Prune shredded VARIANT reads to the extracted field in the
  Parquet reader", is still open, so 2.0.1 does not have it.

## Conclusion

Do not switch to VARIANT on DuckDB 2.0.1. The adaptable path is data-driven
promotion: promote the keys the data shows are frequent into typed columns
(DuckLake adds columns without rewriting files) and keep JSON for the rest.
Nothing names a producer. Recheck VARIANT once duckdb#28272 is released.
