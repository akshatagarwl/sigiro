#!/usr/bin/env node

import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

const now = new Date();
const prefix = `${now.getUTCFullYear()}.${now.getUTCMonth() + 1}`;

const taken = execFileSync(
  "git",
  ["ls-remote", "--tags", "origin", `refs/tags/v${prefix}.*`],
  {
    encoding: "utf8",
  }
)
  .split("\n")
  .map((line) => line.match(/refs\/tags\/v\d+\.\d+\.(\d+)$/)?.[1])
  .filter((n) => n !== undefined)
  .map(Number);
const version = `${prefix}.${taken.length === 0 ? 0 : Math.max(...taken) + 1}`;

const pkg = JSON.parse(readFileSync("package.json", "utf8"));
const bumped = pkg.version;
pkg.version = version;
writeFileSync("package.json", `${JSON.stringify(pkg, null, 2)}\n`);

const changelog = readFileSync("CHANGELOG.md", "utf8");
const heading = `## ${bumped}\n`;
if (!changelog.includes(heading))
  throw new Error(`CHANGELOG.md has no "## ${bumped}" heading to renumber`);
writeFileSync("CHANGELOG.md", changelog.replace(heading, `## ${version}\n`));
console.log(`version: ${bumped} (changesets) -> ${version} (calendar)`);
