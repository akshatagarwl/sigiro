import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import axe from "axe-core";

const origin = process.env.UI_ORIGIN ?? "http://127.0.0.1:21995";
assert.ok(["127.0.0.1", "localhost"].includes(new URL(origin).hostname));
const evidence = path.resolve(process.env.SIGIRO_UI_EVIDENCE ?? ".gridlines/site-sweep");
await mkdir(evidence, { recursive: true });
const session = `sigiro-system-${process.pid}`;
const results = [];
function browser(...args) {
  const response = JSON.parse(execFileSync("agent-browser", ["--session", session, "--json", ...args], {
    encoding: "utf8", maxBuffer: 16 * 1024 * 1024, timeout: 70000,
  }));
  assert.ok(response.success, response.error);
  return response.data;
}
function evaluate(source) {
  const response = JSON.parse(execFileSync("agent-browser", ["--session", session, "--json", "eval", "--stdin"], {
    input: source, encoding: "utf8", maxBuffer: 16 * 1024 * 1024, timeout: 70000,
  }));
  assert.ok(response.success, response.error);
  return response.data.result;
}
try {
  for (const theme of ["light", "dark"]) {
    for (const width of [1440, 390]) {
      browser("set", "viewport", String(width), "1000");
      for (const route of ["", "logs/", "traces/", "profiles/", "sql/"]) {
        browser("open", `${origin}/dashboard/${route}`);
        browser("wait", "#main-content");
        evaluate(`localStorage.setItem('blume-theme', '${theme}'); document.documentElement.classList.remove('light','dark'); document.documentElement.classList.add('${theme}')`);
        browser("wait", "--fn", "!document.querySelector('#main-content [aria-busy=true]')");
        assert.equal(evaluate("document.fonts.ready.then(() => document.fonts.check('13px Inter'))"), true);
        const state = evaluate(`(()=>{const s=getComputedStyle(document.documentElement);return {radius:s.getPropertyValue('--ui-radius').trim(),font:s.getPropertyValue('--ui-font-size').trim(),overflow:document.documentElement.scrollWidth>innerWidth,heading:document.querySelector('header')?.innerText,buttons:[...document.querySelectorAll('[data-slot=button]')].slice(0,8).map(e=>({label:e.textContent,radius:getComputedStyle(e).borderRadius,height:e.getBoundingClientRect().height}))}})()`);
        assert.equal(state.radius, "7px");
        assert.equal(state.font, "13px");
        assert.equal(state.overflow, false, `${route} ${width} document overflow`);
        evaluate(axe.source);
        const violations = evaluate("window.axe.run().then(r=>r.violations.map(v=>({id:v.id,impact:v.impact,targets:v.nodes.map(n=>n.target)})))");
        assert.deepEqual(violations, [], `${route} ${theme} ${width} accessibility`);
        const name = `${route.replace('/', '') || 'overview'}-${theme}-${width}`;
        browser("screenshot", path.join(evidence, `${name}.png`));
        results.push({ route, theme, width, ...state, violations });
      }
    }
  }
  browser("find", "role", "button", "click", "--name", "Local Sigiro Workspace menu", "--exact");
  browser("wait", "[role=menu]");
  browser("screenshot", path.join(evidence, "workspace-menu.png"));
  browser("press", "Escape");
} finally {
  await writeFile(path.join(evidence, "results.json"), JSON.stringify(results, null, 2));
  browser("close");
}
