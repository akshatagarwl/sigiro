// The hosted Query worker, run in workerd by Miniflare, holds /v1/query to
// the policy `sigiro serve` enforces. The allowed and refused queries are the
// native tests' own (crates/segments/tests/{allowed,refused}-queries.json).
//
// Needs the built Workers: `pnpm run build:wasm` and `pnpm run build:query`
// in cloud/.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, test } from "node:test";
import { pathToFileURL } from "node:url";

import type { QueryOutcome, QueryPlan } from "../../cloud/query/src/query.ts";
import {
  empty_segment,
  initSync,
  query_policy,
} from "../../cloud/vendor/segments-wasm/sigiro_segments_wasm.js";

const root = join(import.meta.dirname, "../..");
const cloud = join(root, "cloud");
// miniflare is cloud/'s dependency (the version wrangler runs).
const { Miniflare, convertV4MiniflareOptions } = (await import(
  pathToFileURL(createRequire(join(cloud, "package.json")).resolve("miniflare"))
    .href
)) as typeof import("miniflare");
const refused: string[] = JSON.parse(
  readFileSync(join(root, "crates/segments/tests/refused-queries.json"), "utf8")
);

const accepted: string[] = JSON.parse(
  readFileSync(join(root, "crates/segments/tests/allowed-queries.json"), "utf8")
);

let mf: InstanceType<typeof Miniflare>;
let bundle: string;

before(async () => {
  initSync({
    module: readFileSync(
      join(cloud, "vendor/segments-wasm/sigiro_segments_wasm_bg.wasm")
    ),
  });
  bundle = mkdtempSync(join(tmpdir(), "sigiro-query-worker-"));
  const built = spawnSync(
    join(cloud, "node_modules/.bin/wrangler"),
    [
      "deploy",
      "--dry-run",
      "--outdir",
      bundle,
      "--config",
      "query/wrangler.jsonc",
    ],
    { cwd: cloud, encoding: "utf8" }
  );
  assert.equal(built.status, 0, built.stderr);
  mf = new Miniflare(
    convertV4MiniflareOptions({
      workers: [
        {
          name: "query",
          modulesRoot: bundle,
          // The bundle wrangler would upload: the script and its .wasm modules.
          modules: readdirSync(bundle)
            .filter((file) => file.endsWith(".js") || file.endsWith(".wasm"))
            .sort((a) => (a === "query.js" ? -1 : 1))
            .map((file) => ({
              type: file.endsWith(".wasm") ? "CompiledWasm" : "ESModule",
              path: join(bundle, file),
            })),
          compatibilityDate: "2026-09-01",
          r2Buckets: ["SEGMENTS"],
        },
        {
          // Calls the Query entrypoint as the API worker does, over RPC.
          name: "caller",
          modules: true,
          script: `export default {
          async fetch(request, env) {
            const plan = await request.json();
            plan.views = Object.fromEntries(Object.entries(plan.views).map(
              ([view, source]) => [view, { keys: [], empty: new Uint8Array(source.empty) }]));
            return Response.json(await env.QUERY.run(plan));
          },
        };`,
          compatibilityDate: "2026-09-01",
          serviceBindings: { QUERY: { name: "query", entrypoint: "Query" } },
        },
      ],
    })
  );
});

after(async () => {
  await mf?.dispose();
  rmSync(bundle, { force: true, recursive: true });
});

async function run(sql: string): Promise<QueryOutcome> {
  const plan: Omit<QueryPlan, "views"> & {
    views: Record<string, { empty: number[] }>;
  } = {
    sql,
    maxRows: 100,
    policy: query_policy("temp"),
    // The API worker creates a view for each sigiro_* table the text names.
    views: Object.fromEntries(
      ["sigiro_logs", "sigiro_spans"]
        .filter((view) => sql.includes(view))
        .map((view) => [
          view,
          { empty: [...empty_segment(view.slice("sigiro_".length))] },
        ])
    ),
  };
  const caller = await mf.getWorker("caller");
  const response = await caller.fetch("http://caller/", {
    method: "POST",
    body: JSON.stringify(plan),
  });
  return (await response.json()) as QueryOutcome;
}

test("the Query worker runs what sigiro serve runs", async () => {
  for (const sql of accepted) {
    const outcome = await run(sql);
    assert.ok(outcome.ok, `${sql}: ${JSON.stringify(outcome)}`);
  }
});

// #242: the same instants and the same UTC output as sigiro serve's
// every_connection_runs_in_utc_whatever_the_host_zone.
test("the Query worker computes time as sigiro serve does", async () => {
  const outcome = await run(
    `SELECT date_trunc('hour', make_timestamptz(1796010057317000))::VARCHAR AS trunc_h,
       time_bucket(INTERVAL 5 MINUTE, make_timestamptz(1796010057317000))::VARCHAR AS bucket,
       TIMESTAMP '2026-11-30 03:00:00' = make_timestamptz(1796007600000000) AS naive_is_utc,
       make_timestamptz(epoch_us(now()) - 60000000) > now() - INTERVAL 2 HOUR AS recent,
       (SELECT count(*) FROM sigiro_spans WHERE timestamp > now() - INTERVAL 1 HOUR) AS spans`
  );
  assert.ok(outcome.ok, JSON.stringify(outcome));
  assert.deepEqual(outcome.rows, [
    {
      trunc_h: "2026-11-30 03:00:00+00",
      bucket: "2026-11-30 03:40:00+00",
      naive_is_utc: true,
      recent: true,
      spans: 0,
    },
  ]);
});

test("the Query worker refuses what sigiro serve refuses", async () => {
  for (const sql of refused) {
    const outcome = await run(sql);
    assert.ok(!outcome.ok, `${sql} was allowed`);
    assert.equal(outcome.kind, "rejected", `${sql}: ${outcome.detail}`);
  }
});
