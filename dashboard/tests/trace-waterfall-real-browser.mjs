import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

import axe from "axe-core";

import { traceRenderingFixture } from "./trace-rendering-fixture.mjs";

const origin = process.env.UI_ORIGIN ?? "http://127.0.0.1:20995";
const backend = process.env.SIGIRO_TEST_BACKEND ?? origin;
for (const target of [origin, backend])
  assert.ok(
    ["127.0.0.1", "localhost", "[::1]"].includes(new URL(target).hostname),
    "Measured workload must run only on a local test server"
  );
const evidence = path.resolve(
  process.env.SIGIRO_UI_EVIDENCE ?? ".trace-evidence"
);
await mkdir(evidence, { recursive: true });
const session = `trace-waterfall-${process.pid}`;
const fixture = path.join(evidence, `stream-fixture-${process.pid}.json`);
const executable =
  process.env.CHROMIUM_PATH ??
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const results = {};
let producer;

function browser(...args) {
  const stdout = execFileSync(
    "agent-browser",
    ["--session", session, "--executable-path", executable, "--json", ...args],
    { encoding: "utf8", maxBuffer: 16 * 1024 * 1024, timeout: 70_000 }
  );
  const response = JSON.parse(stdout);
  if (!response.success) throw new Error(response.error);
  return response.data;
}
function evaluate(source) {
  const stdout = execFileSync(
    "agent-browser",
    ["--session", session, "--json", "eval", "--stdin"],
    {
      input: source,
      encoding: "utf8",
      maxBuffer: 16 * 1024 * 1024,
      timeout: 70_000,
    }
  );
  const response = JSON.parse(stdout);
  if (!response.success) throw new Error(response.error);
  return response.data.result;
}
const wait = (condition) =>
  browser("wait", "--fn", condition, "--timeout", "60000");
const clickButton = (name) =>
  browser("find", "role", "button", "click", "--name", name, "--exact");
const screenshot = (name) => {
  wait(
    "document.getAnimations().filter(animation => animation.effect?.getTiming().iterations !== Infinity).every(animation => animation.playState !== 'running')"
  );
  return browser("screenshot", path.join(evidence, `${name}.png`));
};

try {
  const authConfig = await fetch(`${backend}/v1/auth/config`).then((response) =>
    response.json()
  );
  assert.equal(authConfig.mode, "open");
  producer = spawn(
    "python3",
    [
      new URL("../scripts/trace-stream-workload.py", import.meta.url).pathname,
      "--http-port",
      new URL(backend).port,
      "--otlp-port",
      process.env.SIGIRO_TEST_OTLP_PORT ?? "20996",
      "--seconds",
      "25",
      "--output",
      fixture,
    ],
    { stdio: ["ignore", "pipe", "pipe"] }
  );
  let producerErrors = "";
  producer.stderr.on("data", (data) => {
    producerErrors += data;
  });
  let workload;
  const deadline = Date.now() + 15_000;
  while (!workload) {
    try {
      workload = JSON.parse(await readFile(fixture, "utf8"));
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
      assert.ok(
        Date.now() < deadline && producer.exitCode === null,
        producerErrors || "Workload did not start"
      );
      await delay(100);
    }
  }
  const traceUrl = `${origin}/dashboard/traces/?uuid=${workload.trace}`;
  browser("set", "viewport", "1440", "1000");
  browser("open", traceUrl);
  browser("network", "har", "start");
  browser("wait", "[data-trace-workspace]");
  clickButton("Follow trace");
  wait(
    "document.querySelector('.trace-heading [role=status]')?.textContent === 'Live'"
  );
  screenshot("trace-live-desktop");

  wait("document.querySelectorAll('[data-span-row]').length > 2");
  browser("click", `[data-span-row="${workload.root}"]`);
  browser("wait", "[aria-label='Close span inspector']");
  browser("press", "Escape");
  browser(
    "click",
    `[data-span-row="${workload.root}"] [data-slot="waterfall-indicator"]`
  );
  assert.equal(
    evaluate("document.querySelector('[aria-label=\"Close span inspector\"]')"),
    null
  );
  browser(
    "click",
    `[data-span-row="${workload.root}"] [data-slot="waterfall-indicator"]`
  );
  assert.equal(
    evaluate("document.querySelector('[aria-label=\"Close span inspector\"]')"),
    null
  );
  results.selectedGroupCollapse = true;
  const childId = evaluate(
    "document.querySelectorAll('[data-span-row]')[1].getAttribute('data-span-row')"
  );
  browser("click", `[data-span-row="${childId}"]`);
  browser("wait", "[aria-label='Close span inspector']");
  screenshot("trace-floating-inspector");
  browser("press", "Escape");
  assert.equal(
    evaluate("document.activeElement?.getAttribute('data-span-row')"),
    childId
  );
  browser("press", "ArrowRight");
  browser("press", "Enter");
  browser("wait", "[aria-label='Close span inspector']");
  browser("press", "Escape");
  results.cellKeyboardInspect = true;
  browser("click", `[data-span-row="${childId}"]`);
  browser("wait", "[aria-label='Close span inspector']");
  browser("click", "[aria-label='Find spans']");
  wait(
    "document.querySelector('[aria-label=\"Close span inspector\"]') === null"
  );
  assert.equal(
    evaluate("document.activeElement?.getAttribute('aria-label')"),
    "Find spans"
  );
  results.reopenAndEscapeFocus = true;
  results.outsideDismissal = true;

  browser(
    "click",
    `[data-span-row="${workload.root}"] [data-slot="waterfall-indicator"]`
  );
  assert.equal(
    evaluate("document.querySelectorAll('[data-span-row]').length"),
    1
  );
  browser("fill", "[aria-label='Find spans']", "Hash operation");
  clickButton("Zoom in");
  clickButton("Pause stream");
  assert.equal(
    evaluate(
      "document.querySelector('.trace-heading [role=status]').textContent"
    ),
    "Recorded"
  );
  clickButton("Follow trace");
  wait(
    "document.querySelector('.trace-heading [role=status]')?.textContent === 'Live'"
  );
  assert.equal(
    evaluate("new URL(location.href).searchParams.get('span')"),
    childId
  );
  assert.equal(
    evaluate("document.querySelector('[aria-label=\"Find spans\"]').value"),
    "Hash operation"
  );
  assert.ok(
    evaluate("document.querySelectorAll('[data-span-row]').length > 1")
  );
  assert.match(
    browser("get", "text", "[aria-label*='Reset zoom']").text,
    /1\.5/
  );
  browser("fill", "[aria-label='Find spans']", "");
  wait(`document.querySelector('[data-span-row="${workload.root}"]') !== null`);
  assert.equal(
    evaluate("document.querySelectorAll('[data-span-row]').length"),
    1
  );
  results.preservedSelectionSearchZoomExpansion = true;
  browser("focus", `[data-span-row="${workload.root}"]`);
  browser("press", "ArrowRight");
  wait("document.querySelectorAll('[data-span-row]').length > 2");
  wait(
    "document.querySelector('.trace-heading [role=status]')?.textContent === 'Done'"
  );
  assert.equal(producerErrors, "");
  results.explicitCompletion = true;
  clickButton("Pause stream");
  assert.equal(
    evaluate(
      "document.querySelector('.trace-heading [role=status]').textContent"
    ),
    "Done"
  );
  browser("click", "[aria-label*='Reset zoom']");
  clickButton("Errors only");
  browser("click", '[data-span-row][data-error="true"]');
  browser("wait", "[aria-label='Close span inspector']");
  assert.match(
    browser("get", "text", ".trace-inspector [role=alert]").text,
    /404/
  );
  screenshot("trace-error-inspector");
  browser("find", "role", "tab", "click", "--name", "Events", "--exact");
  browser("find", "role", "tab", "click", "--name", "Attributes", "--exact");
  browser("press", "Escape");
  clickButton("Errors only");

  evaluate(axe.source);
  results.axe = await evaluate(
    "window.axe.run().then(({violations})=>violations.map(({id,impact,nodes})=>({id,impact,nodes:nodes.map(n=>n.target)})))"
  );
  assert.deepEqual(results.axe, []);
  browser("focus", "[aria-label='Close panel']");
  if (evaluate("document.documentElement.classList.contains('dark')"))
    browser("press", "d");
  wait("document.documentElement.classList.contains('light')");
  screenshot("trace-light-desktop");
  browser("set", "viewport", "390", "844");
  browser("scrollintoview", `[data-span-row="${childId}"] .trace-span-name`);
  browser("click", `[data-span-row="${childId}"] .trace-span-name`);
  browser("wait", "[aria-label='Close span inspector']");
  screenshot("trace-light-mobile-inspector");
  assert.ok(
    evaluate("document.documentElement.scrollWidth <= innerWidth"),
    "Mobile document overflow"
  );
  const mobileBounds = evaluate(
    "(()=>{const bounds=document.querySelector('.trace-inspector').getBoundingClientRect(); return {left:bounds.left,right:bounds.right,bottom:bounds.bottom,height:innerHeight,width:innerWidth};})()"
  );
  assert.ok(
    mobileBounds.left >= 0 &&
      mobileBounds.right <= mobileBounds.width + 1 &&
      Math.abs(mobileBounds.bottom - mobileBounds.height) < 2
  );
  results.mobileSheet = mobileBounds;
  browser("press", "Escape");
  browser("focus", "[aria-label='Close panel']");
  browser("press", "d");
  screenshot("trace-dark-mobile");

  const rendering = await traceRenderingFixture(
    process.env.SIGIRO_TEST_OTLP_PORT ?? "20996"
  );
  browser("set", "viewport", "1440", "1000");
  browser("open", `${origin}/dashboard/traces/?uuid=${rendering.trace}`);
  browser("wait", "[data-trace-stream-controls] button[aria-pressed]");
  clickButton("Follow trace");
  browser("wait", "[data-trace-workspace]");
  clickButton("Pause stream");
  results.fixtureSummary = evaluate(
    "Object.fromEntries([...document.querySelectorAll('.trace-summary > div')].map(el=>[el.querySelector('dt').textContent,el.querySelector('dd').textContent]))"
  );
  assert.equal(results.fixtureSummary["LLM calls"], "2");
  assert.equal(results.fixtureSummary["Tool calls"], "3");
  assert.equal(results.fixtureSummary["Recorded tokens"], "8.2K");
  assert.equal(results.fixtureSummary["Recorded cost (USD)"], "$0.0047");
  screenshot("trace-genai-dark");
  browser(
    "click",
    `[data-span-row="${rendering.first}"] [data-slot="waterfall-indicator"]`
  );
  screenshot("trace-genai-collapsed");
  browser("click", `[data-span-row="${rendering.llmB}"]`);
  browser("wait", "[aria-label='Close span inspector']");
  assert.match(
    browser("get", "text", ".trace-inspector").text,
    /fixture-provider/
  );
  screenshot("trace-genai-floating-inspector");
  evaluate(axe.source);
  results.fixtureAxe = await evaluate(
    "window.axe.run().then(({violations})=>violations.map(({id,nodes})=>({id,nodes:nodes.map(n=>n.target)})))"
  );
  assert.deepEqual(results.fixtureAxe, []);
  browser("press", "Escape");
  browser("focus", "[aria-label='Close panel']");
  browser("press", "d");
  screenshot("trace-genai-light");
  browser("set", "viewport", "390", "844");
  browser(
    "scrollintoview",
    `[data-span-row="${rendering.llmB}"] .trace-span-name`
  );
  browser("click", `[data-span-row="${rendering.llmB}"] .trace-span-name`);
  browser("wait", "[aria-label='Close span inspector']");
  screenshot("trace-genai-mobile-inspector");
  results.renderingFixture = rendering.trace;
  browser("open", `${origin}/dashboard/traces/?trace_id=${workload.trace}`);
  wait("/\\b1 matching\\b/.test(document.body.innerText)");
  results.explorerRootCount = evaluate(
    "[...document.querySelectorAll('tbody tr')].filter(row => row.textContent.includes('Measured streaming workload')).length"
  );
  assert.equal(
    results.explorerRootCount,
    1,
    "Checkpoints must not duplicate explorer runs"
  );
  if (process.env.TRACE_FIXTURE) {
    const { large } = JSON.parse(
      await readFile(process.env.TRACE_FIXTURE, "utf8")
    );
    browser("set", "viewport", "1440", "1000");
    browser("open", `${origin}/dashboard/traces/?uuid=${large.trace}`);
    browser("wait", "--text", "Showing the first 2,000 spans.");
    assert.equal(
      evaluate(
        "Number(document.querySelector('[data-trace-workspace]').dataset.traceWorkspace)"
      ),
      2000
    );
    assert.ok(
      evaluate("document.querySelectorAll('[data-span-row]').length < 70")
    );
    browser("focus", `[data-span-row="${large.root}"]`);
    browser("press", "End");
    wait("document.activeElement?.getAttribute('aria-rowindex') === '2001'");
    browser("press", "Enter");
    browser("wait", "[aria-label='Close span inspector']");
    screenshot("trace-large-keyboard-inspector");
    results.largeTrace = {
      trace: large.trace,
      loaded: 2000,
      virtualizedEndNavigation: true,
    };
    browser("press", "Escape");
  }
  browser("network", "har", "stop", path.join(evidence, "trace-network.har"));
  results.trace = workload.trace;
  const har = JSON.parse(
    await readFile(path.join(evidence, "trace-network.har"), "utf8")
  );
  const requests = har.log.entries.filter((entry) =>
    entry.request.url.includes("/v1/")
  );
  results.streamResponses = requests
    .filter((entry) => entry.request.url.endsWith("/stream"))
    .map((entry) => entry.response.status);
  assert.ok(results.streamResponses.includes(200));
  assert.ok(
    requests.every((entry) => entry.response.status < 400),
    "Backend HTTP failure"
  );
  assert.ok(
    requests.every(
      (entry) =>
        !entry.request.headers.some(
          (header) => header.name.toLowerCase() === "authorization"
        )
    ),
    "Unexpected open-mode credentials"
  );
  assert.deepEqual(browser("errors").errors, []);
  await writeFile(
    path.join(evidence, "trace-results.json"),
    JSON.stringify(results, null, 2)
  );
  console.log(JSON.stringify(results));
} catch (error) {
  screenshot("trace-failure");
  await writeFile(
    path.join(evidence, "trace-failure.json"),
    JSON.stringify(
      evaluate(
        "({url:location.href,body:document.body.innerText,rows:[...document.querySelectorAll('[data-span-row]')].map(row=>({id:row.dataset.spanRow,expanded:row.getAttribute('aria-expanded')}))})"
      ),
      null,
      2
    )
  );
  throw error;
} finally {
  browser("close");
  if (producer?.exitCode === null) producer.kill("SIGTERM");
}
