#!/usr/bin/env node
// Releases are numbered by calendar: YEAR.MONTH.N, where N counts this
// month's releases from 0 (2026.12.0, 2026.12.1, then 2027.1.0). Changesets
// still writes the changelog, but the patch/minor/major it computes does not
// decide the number: this replaces the version it wrote, in package.json and
// in the changelog heading, before sync-release-version copies it to Cargo.
//
// Every version is new by construction, so a number is never reused for
// different binaries; sigiro.com/dl serves versioned archives as immutable.
// YEAR.MONTH.N is also valid SemVer, which Cargo and `sort -V` need.
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

const now = new Date();
const prefix = `${now.getUTCFullYear()}.${now.getUTCMonth() + 1}`;

// Count this month's tags on origin, not locally: a clone may lack tags.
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
