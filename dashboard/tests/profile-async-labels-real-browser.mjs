import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { chromium } from "playwright";

const origin = process.env.UI_ORIGIN ?? "http://127.0.0.1:21995";
assert.ok(["127.0.0.1", "localhost"].includes(new URL(origin).hostname));
const out = process.env.EVIDENCE_DIR ?? ".gridlines/profile-labels";
await mkdir(out, { recursive: true });
const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
try {
  await page.route("**/v1/query", async (route) => {
    const sql = route.request().postData() ?? "";
    if (!sql.includes("FROM sigiro_profiles")) return route.continue();
    let data = [];
    if (sql.startsWith("SELECT service_name AS s")) {
      await pause(700);
      data = [{ s: "synthetic-api", n: 3 }, { s: "synthetic-worker", n: 2 }];
    } else if (sql.startsWith("SELECT profile_type")) {
      await pause(700);
      data = [{ type: "cpu", unit: "nanoseconds", n: 3 }];
    } else if (sql.startsWith("SELECT stack_trace")) {
      data = [{ stack: ["main", "syntheticOperation"], v: 3000 }];
    } else if (sql.startsWith("SELECT sum(value)")) {
      data = [{ total: 3000, snapshots: 2, rows: 3, linked: 0 }];
    }
    return route.fulfill({ json: data });
  });
  await page.goto(`${origin}/dashboard/profiles/?service=synthetic-api&ptype=cpu&from=1794243300000&to=1794243450000`);
  await page.locator('[data-page="profiles"][data-state="ready"]').waitFor();
  const service = page.getByRole("combobox", { name: "Service", exact: true });
  const type = page.getByRole("combobox", { name: "Profile type", exact: true });
  const before = { service: await service.innerText(), type: await type.innerText(), total: await page.locator("[data-flamegraph-total]").getAttribute("data-flamegraph-total") };
  await page.screenshot({ path: `${out}/closed-async-options.png` });
  await writeFile(`${out}/closed-async-options.json`, JSON.stringify(before, null, 2));
  if (process.env.EXPECT_PROFILE_LABEL_BUG) {
    assert.match(before.service + before.type, /not in window/);
  } else {
    assert.equal(before.service, "synthetic-api");
    assert.equal(before.type, "CPU time");
    assert.equal(before.total, "3000");
    await service.click();
    await page.getByRole("option", { name: "synthetic-worker", exact: true }).click();
    await page.waitForFunction(() => document.querySelector('[data-action="profile-service"]')?.textContent === "synthetic-worker");
    await page.goto(`${origin}/dashboard/profiles/?service=missing-service&ptype=cpu`);
    await page.waitForFunction(() => document.querySelector('[data-action="profile-service"]')?.textContent?.includes('not in window'));
    assert.match(await service.innerText(), /missing-service \(not in window\)/);
  }
} finally {
  await browser.close();
}
