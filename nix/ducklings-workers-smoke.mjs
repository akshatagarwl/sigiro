// Loads the Nix-built @ducklings/workers package in Node and checks that the
// gatekeeper extension is compiled in, at the pinned release, and enforces a policy.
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
