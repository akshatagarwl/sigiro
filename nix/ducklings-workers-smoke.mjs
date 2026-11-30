// Loads the Nix-built @ducklings/workers package in Node and checks that the
// gatekeeper extension is compiled in, at the pinned release, and enforces a policy,
// and that icu is compiled in, so TIMESTAMPTZ behaves as in `sigiro serve`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const pkg = process.argv[2];
const { init, DuckDB } = await import(join(pkg, "dist/index.js"));
const wasmModule = new WebAssembly.Module(
  readFileSync(join(pkg, "dist/wasm/duckdb-workers.wasm"))
);
await init({ wasmModule });
// Configured below, so the configuration is not locked at startup.
const connection = new DuckDB({ lockConfiguration: false }).connect();

const [gatekeeper] = await connection.query(
  "SELECT extension_version FROM duckdb_extensions() WHERE extension_name = 'gatekeeper' AND loaded"
);
assert.equal(gatekeeper?.extension_version, process.argv[3]);

// TIMESTAMPTZ needs icu for time zones, arithmetic and bucketing.
await connection.execute("SET TimeZone = 'Asia/Kolkata'");
const [tz] = await connection.query(`
  SELECT
    current_setting('TimeZone') AS zone,
    (TIMESTAMPTZ '2026-11-30 03:41:00+00' > now() - INTERVAL 100 YEAR) AS recent,
    date_trunc('hour', TIMESTAMPTZ '2026-11-30 03:41:00+00')::VARCHAR AS hour,
    time_bucket(INTERVAL 5 MINUTE, TIMESTAMPTZ '2026-11-30 03:41:00+00')::VARCHAR AS bucket,
    epoch_us(TIMESTAMPTZ '2026-11-30 03:41:00+00' - INTERVAL 1 HOUR) AS earlier
`);
assert.equal(tz?.zone, "Asia/Kolkata");
assert.equal(tz?.recent, true);
assert.equal(tz?.hour, "2026-11-30 09:00:00+05:30");
assert.equal(tz?.bucket, "2026-11-30 09:10:00+05:30");
assert.equal(Number(tz?.earlier), Date.UTC(2026, 10, 30, 2, 41) * 1000);
await connection.execute("SET TimeZone = 'UTC'");

await connection.execute(
  "CREATE TEMP VIEW t AS SELECT 1 AS a, '{\"k\": 1}' AS body"
);
await connection.query(
  "CALL gatekeeper_configure(allowed_tables := [{catalog: 'temp', schema_path: ['main'], 'table': 't'}])"
);
await connection.query("CALL gatekeeper_enforce()");

for (const sql of [
  "SELECT string_agg(a::VARCHAR, ',') FROM t",
  "SELECT json_valid(body) FROM t",
  "DESCRIBE t",
  "SUMMARIZE t",
]) {
  await connection.query(sql);
}
for (const sql of [
  "SELECT getenv('HOME')",
  "SELECT * FROM read_csv('/etc/passwd')",
  "SELECT * FROM information_schema.tables",
]) {
  await assert.rejects(connection.query(sql), /Gatekeeper denied/u, sql);
}
console.log("ok");
