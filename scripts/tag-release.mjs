#!/usr/bin/env node

import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";

const git = (...args) => execFileSync("git", args, { encoding: "utf8" }).trim();
const output = (value) => {
  if (process.env.GITHUB_OUTPUT)
    appendFileSync(process.env.GITHUB_OUTPUT, `tag=${value}\n`);
};

execFileSync("node", ["scripts/sync-release-version.mjs", "--check"], {
  stdio: "inherit",
});

const { version } = JSON.parse(readFileSync("package.json", "utf8"));
const tag = `v${version}`;
if (git("ls-remote", "--tags", "origin", `refs/tags/${tag}`)) {
  console.log(`${tag} already exists on origin; nothing to tag or release`);
  output("");
} else {
  git("tag", "-a", tag, "-m", `sigiro ${version}`);
  git("push", "origin", `refs/tags/${tag}`);
  console.log(`pushed ${tag}`);
  output(tag);
}
