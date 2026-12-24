# Contributing to Sigiro

Thanks for helping. Bug reports, fixes, and small focused pull requests are welcome.
For a larger change, open an issue first so we can agree on the approach.

## Before you start

* Read [CONTEXT.md](CONTEXT.md) for the project's vocabulary.
* Never commit secrets, tokens, customer data, or personal paths. CI runs
  [gitleaks](https://github.com/gitleaks/gitleaks) on every pull request.

## Set up

Follow [Build from source](README.md#build-from-source): the binary is built
with Nix, the only tool you install. `nix develop` supplies Rust,
wasm-bindgen, Python, Node, pnpm and the local service stacks below;
`nix develop .#javascript` is the
smaller shell for website, auth and release work. All tool versions come from
the locked Nix inputs and `rust-toolchain.toml`; do not install them with
Homebrew, mise, rustup or global npm packages. No cloud accounts or secrets
are needed to build or test. There is no task runner.

Enable the pre-commit hook once per clone:

```sh
git config core.hooksPath .githooks
```

`.githooks/pre-commit` runs `nix run .#pre-commit` (`nix/pre-commit.nix`):
rustfmt on staged Rust files, nixfmt on staged Nix files and gitleaks on the
staged changes, all from the flake. It checks the files as they are in the
working tree and does not rewrite them; fix with `cargo fmt` or `nix fmt`.

Install JavaScript dependencies from the repository root with
`pnpm install --frozen-lockfile`, and in each package directory (`auth/`,
`cloud/`, `dashboard/`, `www/`) with its own frozen lockfile, for example
`pnpm -C dashboard install --frozen-lockfile`. Run installs explicitly; package
scripts do not install dependencies. `cloud/` imports a generated WASM module,
so run `pnpm -C cloud run build:wasm` once before `pnpm -C cloud run check`.
Its query worker's DuckDB, `@ducklings/workers` with the gatekeeper extension
compiled in, is the flake's `ducklings-workers` package
(`nix/ducklings-workers.nix`, built with Emscripten), linked from
`cloud/vendor/`: run `pnpm -C cloud run build:query` before installing
`cloud/`'s dependencies. `pnpm -C cloud run test:query` then runs the query
worker in workerd and checks it refuses what `sigiro serve` refuses.

For a complete binary with embedded dashboard and docs, use `nix run . -- serve`.
For frontend editing, use `pnpm -C dashboard run dev` or `pnpm -C www run dev`.
Production planning/deployment remain explicit
`pnpm -C www run alchemy:plan` / `pnpm -C www run alchemy:deploy` commands.

### Local PostgreSQL and RustFS

The service stacks run natively under
[process-compose](https://github.com/F1bonacc1/process-compose), with every
server from nixpkgs; Docker is not needed (`nix/dev-services.nix`).

* `nix run .#dev-services` starts RustFS on `127.0.0.1:9000` (console on
  9001, keys `rustfsadmin`) with the `sigiro` bucket, for running sigiro with
  `SIGIRO_S3_*`. Run it from the repository root. Ctrl-C stops everything.
  State lives in `.dev/`; delete it to start over. Pass `--tui` for
  process-compose's terminal UI.

### Building and testing

Build and test with `nix build`, as CI does; there is no `target/` to keep.
The dependency artifacts are their own derivations (`rust-deps`,
`rust-workspace-deps`, `rust-wasm-deps`), so after the first build an edit
recompiles only the sigiro crates, and every checkout and clone shares the
same store paths.

| What | Command |
|---|---|
| A debug binary, for the edit loop | `nix build .#dev` (`./result/bin/sigiro`) |
| The release binary, with dashboard and docs | `nix build` |
| The release binary alone | `nix build .#unbundled` |
| Tests | `nix build .#checks.<system>.test -L` |
| Clippy | `nix build .#checks.<system>.clippy -L` |
| cloud/'s WebAssembly module | `nix build .#segments-wasm` |
| Everything CI checks | `nix flake check -L` |

On an M-series Mac, a one-line edit rebuilds `.#dev` in about 90 seconds and
`.#unbundled` in about 5.5 minutes: release builds use thin LTO and one
codegen unit. A dependency artifact that is not in the binary cache is built
once, then reused from the store.

`<system>` is `aarch64-darwin`, `x86_64-linux` or `aarch64-linux`. A failing
test fails the build; `-L` prints its output. The flake sees only files git
tracks, so `git add -N` a new file before building.

`nix develop` stays the shell for the tools around the build: rustfmt,
rust-analyzer, `cargo kani`, Node and pnpm. Use cargo there for one-off
debugging only (`target/` is ignored by git); the build of record is
`nix build`. With direnv and nix-direnv installed, run `direnv allow` once to
activate the pinned shell automatically.

Linux additionally provides `nix develop .#mold` and `nix develop .#wild`
for linker comparisons with cargo. They keep separate caches in
`target/dev-mold` and `target/dev-wild`; the first build of each is cold. Neither linker is selected
by default. Apple Silicon macOS uses its normal linker and the default shell; mold and Wild
shells are intentionally absent there. These are development-only choices:
release and CI builds continue to use the existing toolchain.

### How the build works

`flake.nix` and `nix/` build the binary from locked inputs in an offline build
sandbox. `nix build --rebuild` can check whether a rebuild is byte-for-byte
identical; that comparison has not been recorded for this build. Nothing is pinned twice: Rust comes from
`rust-toolchain.toml`, Node and pnpm from the locked nixpkgs, and the version
from `Cargo.toml`.

* DuckDB comes from the [duckdb-static](https://github.com/akshatagarwl/duckdb-static)
  flake input: one static archive with every extension sigiro uses compiled
  in (core_functions, parquet, json, icu, ducklake, httpfs, postgres_scanner,
  quack) and their C dependencies. It updates itself and has its own binary
  cache; sigiro follows its nixpkgs. duckdb-static links community extensions
  only on request: `flake.nix` asks for gatekeeper, which enforces the query
  policy. That archive is not in duckdb-static's cache, so it builds from
  source when DuckDB or gatekeeper changes. The hosted query worker's DuckDB
  (`nix/ducklings-workers.nix`) reuses the same DuckDB, httpfs and gatekeeper
  sources, so both enforce the same gatekeeper release. sigiro registers the
  extensions at startup (`src/pool.rs`) and never downloads or loads an
  extension at run time. To pick up a new DuckDB, run
  `nix flake update duckdb-static` and update the version pins in
  `src/storage.rs` and `src/quack.rs` if they changed.
* `rust.nix`: crane builds for nixpkgs' static platform: musl on Linux, so the
  binary is fully static; static libraries on macOS, linking only the system's
  libSystem and libc++. Dependencies are compiled once and shared. The
  `portable` check fails if the binary links anything outside the OS, and the
  build fails if any store path is left in it.
* `dashboard.nix`, `docs.nix`: the two static exports the binary embeds.
  Their npm dependencies come directly from committed `pnpm-lock.yaml` files.
  `pnpm-project.nix` fetches the locked dependencies for offline, frozen installs;
  there is no lockfile translation or second package manager.
* The docs' API reference is rendered from `sigiro openapi`, the spec of the
  binary being built, rather than from the live sigiro.com spec.
* `image.nix`: nix2container image metadata referencing just the static binary;
  no image archive is stored in the Nix store. `nix build .#image` builds this
  Linux system's metadata; `nix run .#image.copyToDockerDaemon` loads Docker.
  The pinned `akshatagarwl/nix2container` fork preserves Docker's Healthcheck
  field (upstream PR #198); return upstream once that fix is merged.
* `image-check.nix`: sandboxed config, ownership, layer and binary-identity
  checks, run by `nix flake check` without Docker or network access.
* `publish-image.nix`: `nix run .#publish-image -- ghcr.io/akshatagarwl/sigiro:<tag>`
  pushes the linux/amd64 and linux/arm64 images as `<tag>-amd64` and
  `<tag>-arm64`, then makes `<tag>` an index over both, skipping blobs the
  registry already has (log in with `docker login` first). Each binary is
  compiled natively on its own system and fetched from the cache; publishing
  needs both cached binaries but no QEMU. CI (`.github/workflows/ci.yml`)
  builds and health-checks images on native runners on every push to main, then
  publishes that commit's image as `sha-<12-character commit>`; releases also
  publish the version and `latest` tags.

All CI is the one `build` job in `.github/workflows/ci.yml`, run once per
native system because a job runs on one machine: x86_64-linux runs everything
(secret scan, changeset warning, `nix flake check`, smoke tests, linkers,
image health); aarch64-linux and aarch64-darwin build, check and smoke-test
their own binary. `nix flake check` includes the `javascript` check
(`nix/javascript-check.nix`): oxfmt, oxlint and the dashboard typecheck, run
offline from the pnpm lockfiles. On main and `v*` tags the
`release` job then publishes the image and, for a new version, the release.

After changing a `pnpm-lock.yaml`, update the matching `hash`: dashboard in
`nix/dashboard.nix`, www in `nix/docs.nix`, the root and auth in
`nix/javascript-check.nix`. Set it to `""`, run `nix build .#dashboard`,
`.#docs` or `.#checks.<system>.javascript`, and copy the `got:` hash from the
error.

Without the duckdb-static cache, the first build compiles DuckDB (most of an
hour). The flake declares no caches itself; add them to `/etc/nix/nix.conf`
(or `nix.settings` on NixOS, or `determinateNix.customSettings` with
Determinate Nix):

```
extra-substituters = https://akshat-sigiro-builds.cachix.org https://github.com/akshatagarwl/duckdb-static/releases/download/nix-cache
extra-trusted-public-keys = akshat-sigiro-builds.cachix.org-1:YjaKP3P+EoMjSjDAN1yI5U5dbZr5l9yNI5qeFphJvA8= duckdb-static.github.akshatagarwl-1:1yQ0flJ3vpCoIicGqSTO8gHezxiCOj2M0VLyJXXqQVQ=
```

### Shared build cache

CI and developer machines share the public `akshat-sigiro-builds` Cachix cache.
Downloads require no credentials. On NixOS, declare the cache URL and public
key above through `nix.settings.extra-substituters` and
`nix.settings.extra-trusted-public-keys` instead of editing the generated
`nix.conf`.

CI uses the official `cachix/cachix-action` with its post-build-hook daemon.
The Cachix client is pinned through `.#cache-client`. New build outputs upload
automatically; no repository scripts or changes to build commands are needed.
Forked CI runs without a write token remain read-only.

On hcpc, Nix's system-wide `post-build-hook` queues newly built Sigiro outputs
to a systemd-managed Cachix daemon. Normal `nix build` and `nix flake check`
commands trigger background uploads. The hook selects store names containing
`-sigiro-`; required runtime closures upload too. Unrelated output roots are
not queued. Do not use a whole-store watcher with this public cache: it could
publish machine configuration and unrelated projects.

The PC daemon receives its cache-scoped token using systemd `LoadCredential`
from `~hc/.config/cachix/akshat-sigiro-builds.token` (mode `0600`). CI uses its
separate `CACHIX_AUTH_TOKEN` secret. Keep credentials outside the repository and
Nix store; never put token contents in Nix settings.

Hooks apply to newly built outputs, not substituted or already-valid paths.
The initial existing PC artifacts have been seeded separately. Uploading is
asynchronous, so a build can finish before its outputs become downloadable.
For another machine, use Cachix's documented post-build-hook/daemon setup or
`cachix watch-exec akshat-sigiro-builds -- nix build` for a one-off session.

The exposed `rust-deps`, `rust-workspace-deps`, and `rust-wasm-deps` packages
make Crane artifacts reusable alongside application, dashboard, docs, and check
outputs. These are Nix outputs, not the incremental Cargo `target/` directory.
Reusing an output requires the same derivation, including platform and locked
inputs; Linux builds do not replace native macOS or ARM64 builds. Monitor cache
storage: three platforms and multiple revisions may exceed the free 5 GB tier.

## Repository layout

| Path | What it is |
|---|---|
| `src/`, `crates/` | Rust: the `sigiro` binary (ingest, query, CLI, MCP), `sigiro-core`, segment format (+ WASM build) |
| `cloud/` | Hosted service: Cloudflare Worker and Durable Object cells |
| `auth/` | Hosted auth: Better Auth on Workers + D1 (OAuth, device flow, organizations) |
| `dashboard/` | Web dashboard (Next.js static export), embedded in the binary |
| `www/` | Website and documentation (sigiro.com/docs) |
| `tests/` | Rust integration tests and end-to-end tests |
| `experiments/` | Experiments kept for reproduction, not built or run by CI (`dyndrv`: rejected build experiment, separate flake; `contrast`: trace contrast ranking with injected faults) |

## Make a change

No plain comments: Rust allows only `///` and `//!` doc comments and a
`// SAFETY:` comment on each `unsafe` block (clippy's
`undocumented_unsafe_blocks` requires one); TypeScript and JavaScript allow
only `/** */` doc comments and tool directives such as `@ts-expect-error` or
`oxlint-disable-next-line`. Put the why in a doc comment, the commit message,
or clearer code. `ast-grep scan` (`sgconfig.yml`) enforces it in
`nix flake check` (the `ast-grep` check) and in the pre-commit hook. Generated
code under `crates/segments/src/otel_proto/` is exempt.

1. Branch from `main`.
2. Keep the change to one concern and include tests for behaviour changes.
3. Run the checks for what you touched:
   * Rust: `nix flake check` (rustfmt, clippy, tests, the binary and its
     portability, and the Kani proofs). Run single
     checks with `nix build .#checks.<system>.<name>` rather than plain `cargo`, so their
     outputs are cached and reused by CI.
   * Proofs: see [Kani proofs](#kani-proofs) below.
   * TypeScript: `nix build .#checks.<system>.javascript` (formatting, lint,
     dashboard typecheck), plus the package's own
     `check` script (for example `pnpm -C auth run check`)
4. Use [Conventional Commits](https://www.conventionalcommits.org/) for commit
   messages and the PR title, for example `fix(ingest): reject empty batches`.
5. If the change is visible to people who run `sigiro`, add a changeset (below).
6. Open a pull request that says what changed, why, and how you tested it.

## Kani proofs

[Kani](https://model-checking.github.io/kani/) checks a property for every
input rather than the cases a test picks. Harnesses sit next to the code as
`#[cfg(kani)] mod proofs`, like `mod tests`, in `crates/sigiro-core`: the
`sigiro` crate's dependencies do not compile under Kani. Run them with
`nix build .#checks.<system>.kani` (x86_64-linux and aarch64-darwin), or
`cargo kani -p sigiro-core` in the dev shell.

What Kani proves in about a second, and what it does not finish:

* Prove pure decision logic: state machines (`disk_gate::step`), retry
  schedules (`delivery::delivery_step`), caps and limits. Move such logic
  into `sigiro-core` to prove it.
* Two kinds of property pay off: "never panics or overflows for any input"
  (this found two overflows, in `day_end_us` and the INTERVAL conversion), and
  rules such as "never accepts ingest over the cap".
* Leave exact arithmetic (`rem_euclid` equalities on `i64`), strings,
  parsers, Arrow and I/O to unit tests: their proofs time out.
* Constrain inputs only to what callers can pass (`kani::any_where`), and say
  why in the harness.
* When a harness fails, `cargo kani -Z concrete-playback
  --concrete-playback=print --harness <name>` prints the failing input; add it
  as a unit test with the fix.
* The check stops any harness after a minute. One that needs longer has the
  wrong shape: split the input range or weaken the property.

## Replay and fault tests

A replay test sends one recorded OTLP request stream (a cassette) to two
servers and compares every stored row, so it needs no assertions about what
ingest should store, only that two runs agree.

* `scripts/replay-cassette.sh <out.jsonl>` writes a deterministic cassette of
  traces, logs and metrics.
* `scripts/replay-diff.sh <cassette> <sigiro-a> <sigiro-b>` replays it into
  both binaries and diffs the tables. Pass two builds to see every row a
  change altered, or one build twice with faults on the second side:
  concurrent clients, kills, pauses and failure points.
* `scripts/replay-faults.sh <cassette> <sigiro>` runs every fault scenario
  and prints one line each. It needs a binary built with
  `cargo build --features failpoints`.

A failure point is a named place where a test ends the process, fails the
operation, sleeps or panics (`src/failpoint.rs`). Without the `failpoints`
feature the points do nothing, and no release is built with it. When a bug
depends on where a crash or an error lands, add a point there with
`failpoint::hit` or `failpoint::reach` and a scenario for it.

These scripts are not part of `nix flake check`; run them by hand after a
change to ingest, checkpointing or the writer's lifecycle.

## Changesets

The changelog comes from
[Changesets](https://github.com/changesets/changesets). Run
`pnpm run changeset`, pick any bump (it is not used; see below), and write one
line for the changelog. Commit the generated `.changeset/*.md` file with your
change.

Releases are numbered by calendar: `YEAR.MONTH.N`, where `N` counts that
month's releases from 0 (`2026.12.0`, `2026.12.1`, then `2027.1.0`).
`scripts/calver.mjs` sets the number, so a version is never reused, and it is
still valid SemVer for Cargo and `sort -V`. Say a change is breaking in its
changeset line, not through the bump.

The repository root (`package.json`, named `sigiro`) is the only versioned
package; its `version` is the binary's version. `auth/`, `cloud/`,
`dashboard/` and `www/` are not versioned. A PR that touches `src/`, `crates/`,
`dashboard/`, `build.rs` or `Cargo.toml` without a changeset gets a CI warning,
never a failure. For changes that need no changelog line, ignore it or run
`pnpm run changeset --empty`.

## Releases

1. When `main` has pending changesets, a maintainer (or an agent) runs
   `pnpm run release:pr`. From `origin/main` it runs `pnpm run release:version`,
   which numbers the release by calendar in `package.json`, copies it into `Cargo.toml` and
   `Cargo.lock`, adds the release to `CHANGELOG.md` and deletes the consumed
   changesets. It then commits on `release/v<version>`, pushes and opens the PR
   with `gh`. `pnpm run release:pr --dry-run` shows the commit without pushing.
2. CI runs on that PR like any other. Review the changelog, then
   merge it.
3. On the push to `main`, the `release` job in `ci.yml` sees a version with no
   tag, pushes `v<version>` and, in the same run, publishes three archives and
   `SHA256SUMS` on a GitHub Release, plus the version and `latest` images. sigiro-infra then copies the release to
   sigiro.com/dl.

Release notes should lead with user-visible changes, then list supported
OS/architecture combinations from the actual uploaded archives, install/update
instructions, checksum verification, and known limitations or breaking changes.
Keep the generated contributor/PR changelog below that summary. Do not imply that
unreleased `main` features are included in an existing version, and do not replace
published archives or checksums just to improve the presentation.

Every release must say whether stored telemetry stays readable. If
`schema::create_tables` changed in a way an existing catalog cannot satisfy,
bump `STORAGE_FORMAT_VERSION` in `src/storage.rs` and say in the release notes
that older data directories must be moved aside. Before 1.0 there are no
migrations: a build refuses a catalog with another format, or with telemetry
and no format, before it accepts traffic.

Every other push to `main` finds the tag already there and does nothing.
The `release` job refuses a tag that does not match `Cargo.toml` and a version
that already has a GitHub Release. If a release fails after the tag is pushed,
re-run the failed jobs of that run, or run CI manually on the tag
(`gh workflow run ci.yml --ref v<version>`). Pushing a `v*` tag by hand
releases it too. No GitHub App, PAT or repository setting is
involved.

## What CI runs on forks

Pull requests from forks run the same `build` job without repository secrets:
they read the binary cache but never write to it. The `release` job runs only
for main and `v*` tags.

## Repository presentation

Keep the GitHub About description, website (`https://sigiro.com`), and topics
aligned with the README. Topics describe the product; version tags identify
releases. Name the FSL license explicitly rather than calling the application
OSI-approved open source.

The repository social card is [`.github/social-preview.png`](.github/social-preview.png)
(1280×640). Upload it under the repository's **Settings → General → Social preview**;
committing the image alone does not configure GitHub's preview. The dashboard
crop shows example telemetry, not a production benchmark. The website's Open
Graph card is a separate asset with its own generation process.

## Reporting security issues

Do not open a public issue. See [SECURITY.md](SECURITY.md).
