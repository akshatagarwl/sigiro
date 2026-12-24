{
  description = "sigiro: a single-binary OpenTelemetry backend";

  # The signed binary caches (sigiro outputs, prebuilt DuckDB) belong in the
  # machine's nix.conf (CONTRIBUTING.md), not in a nixConfig here: Nix applies
  # a flake's nixConfig only for trusted users, and for everyone else it asks
  # on the terminal (which hangs direnv) or warns that it ignored the keys.

  inputs = {
    # DuckDB with every extension sigiro uses compiled in, as one static
    # archive. sigiro follows its nixpkgs, so it links the archive with the
    # same static toolchain and C++ runtime.
    duckdb-static.url = "github:akshatagarwl/duckdb-static";
    nixpkgs.follows = "duckdb-static/nixpkgs";
    # The build script for the hosted Query worker's DuckDB (cloud/query,
    # nix/ducklings-workers.nix).
    ducklings = {
      url = "github:akshatagarwl/ducklings";
      flake = false;
    };
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The container image builder (nix/image.nix). A fork of
    # nlewo/nix2container carrying nlewo/nix2container#198, which keeps the
    # image's Healthcheck; return to upstream once that merges.
    nix2container = {
      url = "github:akshatagarwl/nix2container/healthcheck";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Kani, the Rust model checker (`cargo kani`, `nix build .#checks.<system>.kani`),
    # from NixOS/nixpkgs#596902 until it merges. Its own nixpkgs: Kani needs
    # rustc 1.100, which sigiro's nixpkgs lacks. Switch to `nixpkgs.kani` then.
    nixpkgs-kani.url = "github:Princemachiavelli/nixpkgs/3e7d2de8207ce81cd6a6d4a8a410a4fd1860bb3e";
  };

  outputs =
    {
      self,
      nixpkgs,
      duckdb-static,
      ducklings,
      crane,
      rust-overlay,
      nix2container,
      nixpkgs-kani,
    }:
    let
      inherit (nixpkgs) lib;

      # Native release hosts supported by the pinned nixpkgs (.github/workflows/ci.yml).
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];

      # Container platforms: Docker architecture name -> the system whose
      # static binary it ships.
      imageSystems = {
        amd64 = "x86_64-linux";
        arm64 = "aarch64-linux";
      };

      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      version = cargoToml.package.version;
      toolchainFile = (builtins.fromTOML (builtins.readFile ./rust-toolchain.toml)).toolchain;

      perSystem =
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
            # FSL-1.1-ALv2 is source-available, not free, and is marked so.
            config.allowUnfreePredicate = pkg: lib.getName pkg == "sigiro";
          };

          # The binary is built for nixpkgs' static platform: musl on Linux
          # (fully static), static libraries on macOS (see nix/rust.nix).
          staticTarget = pkgs.pkgsStatic.stdenv.hostPlatform.rust.rustcTarget;

          # The pinned toolchain (rust-toolchain.toml) with the static target,
          # and wasm32 for crates/segments-wasm.
          buildToolchain = pkgs.rust-bin.stable.${toolchainFile.channel}.minimal.override {
            extensions = [
              "clippy"
              "rustfmt"
            ];
            targets = [
              staticTarget
              "wasm32-unknown-unknown"
            ];
          };
          # For the dev shell: everything rust-toolchain.toml lists, plus
          # editor support.
          devToolchain = (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml).override {
            extensions = [
              "clippy"
              "rustfmt"
              "rust-src"
              "rust-analyzer"
            ];
          };
          craneLib = (crane.mkLib pkgs).overrideToolchain (_: buildToolchain);

          # The default archive plus community extensions, which duckdb-static
          # links only on request and does not cache: gatekeeper, which
          # enforces sigiro's query policy (src/query_policy.rs), quackie_stack,
          # which reads coding-agent session logs (src/agent_logs.rs),
          # textplot, whose text charts queries may draw, and the host readers
          # cpustat, loadavg, memstat, fsstat, netif, procstat and launchd
          # (src/host_metrics.rs).
          duckdb = nixpkgs.legacyPackages.${system}.pkgsStatic.callPackage duckdb-static.lib.package {
            communityExtensions = [
              "cpustat"
              "fsstat"
              "gatekeeper"
              "launchd"
              "loadavg"
              "memstat"
              "netif"
              "procstat"
              "quackie_stack"
              "textplot"
            ];
          };
          # The same DuckDB and gatekeeper for the hosted Query worker.
          # `pnpm -C cloud run build:query` builds it.
          ducklings-workers = pkgs.callPackage ./nix/ducklings-workers.nix {
            inherit ducklings duckdb;
          };

          rust = pkgs.callPackage ./nix/rust.nix { inherit craneLib duckdb version; };
          # Kani on the systems NixOS/nixpkgs#596902 was tested on.
          kani =
            if
              builtins.elem system [
                "x86_64-linux"
                "aarch64-darwin"
              ]
            then
              nixpkgs-kani.legacyPackages.${system}.kani
            else
              null;
          dashboard = pkgs.callPackage ./nix/dashboard.nix { inherit version; };
          docs = pkgs.callPackage ./nix/docs.nix {
            inherit version;
            inherit (rust) openapi;
          };
          javascriptPackages = [
            pkgs.nodejs_24
            pkgs.pnpm_10
            pkgs.git
            pkgs.gh
          ];
          # `dev-services` (nix/dev-services.nix) is not on the shell's PATH: it
          # carries RustFS, which cache.nixos.org does not always have for
          # aarch64-linux and which gets rustc killed when CI compiles it (#233).
          # Start it with `nix run .#dev-services`.
          services = pkgs.callPackage ./nix/dev-services.nix { };
          devPackages =
            javascriptPackages
            ++ [
              devToolchain
              # Must equal the locked wasm-bindgen crate; `segments-wasm` checks it.
              pkgs.wasm-bindgen-cli
              # scripts/package-native-artifact.py, which sigiro-infra's release runs.
              pkgs.python3
              # Structural lint (sgconfig.yml): no plain comments.
              pkgs.ast-grep
            ]
            # `cargo kani`: the proof harnesses (nix/kani-check.nix).
            ++ lib.optional (kani != null) kani;
          devEnv = rust.targetEnv // {
            CARGO_PROFILE_DEV_INCREMENTAL = "true";
            CARGO_PROFILE_TEST_INCREMENTAL = "true";
          };
          linkerShell =
            linker:
            let
              cc = pkgs.pkgsStatic.stdenv.cc;
              # Give GCC a supported linker name and the static-target prefix;
              # the native mold/Wild packages do not provide these aliases.
              # Unwrapped: the native wrapper assumes a glibc dynamic link and
              # adds glibc's loader, which aarch64 GCC's `-Bstatic` does not stop.
              linkerExe = lib.getExe pkgs."${linker}-unwrapped";
              linkerBins = pkgs.linkFarm "sigiro-${linker}-bin" [
                {
                  name = "${cc.targetPrefix}ld.bfd";
                  path = linkerExe;
                }
                {
                  name = "ld.bfd";
                  path = linkerExe;
                }
              ];
              driver = pkgs.writeShellScript "sigiro-${linker}-linker" ''
                exec ${cc}/bin/${cc.targetPrefix}cc -B${linkerBins}/ -fuse-ld=bfd "$@"
              '';
              targetUpper = lib.toUpper (builtins.replaceStrings [ "-" ] [ "_" ] staticTarget);
            in
            pkgs.mkShell {
              packages = devPackages;
              env = devEnv // {
                "CARGO_TARGET_${targetUpper}_LINKER" = "${driver}";
                CARGO_TARGET_DIR = "target/dev-${linker}";
              };
            };
          # One image per Linux system, all assembled by this system's tools
          # from the binaries the others build.
          containerTools = nix2container.packages.${system};
          linuxImages = lib.mapAttrs (
            architecture: imageSystem:
            pkgs.callPackage ./nix/image.nix {
              inherit version architecture;
              inherit (containerTools) nix2container;
              inherit (bySystem.${imageSystem}.packages) sigiro;
            }
          ) imageSystems;
          hostArchitecture = pkgs.stdenv.hostPlatform.go.GOARCH;
          # `.githooks/pre-commit` runs this with `nix run .#pre-commit`.
          pre-commit = pkgs.callPackage ./nix/pre-commit.nix { toolchain = buildToolchain; };
          sigiro = rust.bundle {
            inherit dashboard docs;
            # `sigiro --version` names the commit.
            commit = self.shortRev or self.dirtyShortRev or null;
          };
        in
        {
          packages = {
            default = sigiro;
            inherit
              sigiro
              dashboard
              docs
              duckdb
              ducklings-workers
              ;
            inherit (rust) openapi unbundled;
            cache-client = pkgs.cachix;
            # CI's secret scan; the pre-commit hook uses the same build.
            inherit (pkgs) gitleaks;
            inherit pre-commit;
            inherit (services) dev-services;
            rust-deps = rust.binArtifacts;
            # The edit/build loop: `nix build .#dev`, a debug build without the
            # dashboard or docs.
            inherit (rust) dev;
            rust-dev-deps = rust.devArtifacts;
            rust-workspace-deps = rust.workspaceArtifacts;
            rust-wasm-deps = rust.wasmArtifacts;
            # cloud/'s WebAssembly module (`pnpm -C cloud run build:wasm`).
            segments-wasm = rust.segmentsWasm;
          }
          // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            # This system's image: `nix run .#image.copyToDockerDaemon`.
            image = linuxImages.${hostArchitecture};
            # Every Linux platform under one tag (nix/publish-image.nix).
            publish-image = pkgs.callPackage ./nix/publish-image.nix {
              skopeo = containerTools.skopeo-nix2container;
              images = linuxImages;
            };
          };

          checks =
            rust.checks
            // {
              inherit sigiro pre-commit;
              ast-grep = pkgs.callPackage ./nix/ast-grep-check.nix { };
              javascript = pkgs.callPackage ./nix/javascript-check.nix {
                inherit version;
                dashboardDeps = dashboard.pnpmDeps;
                wwwDeps = docs.pnpmDeps;
              };
              portable = rust.portable sigiro;
            }
            // lib.optionalAttrs (kani != null) {
              kani = pkgs.callPackage ./nix/kani-check.nix {
                inherit craneLib kani version;
                inherit (rust) src;
              };
              home-manager-module = pkgs.callPackage ./nix/home-manager-check.nix {
                module = self.homeManagerModules.default;
              };
            }
            // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              image = pkgs.callPackage ./nix/image-check.nix {
                skopeo = containerTools.skopeo-nix2container;
                image = linuxImages.${hostArchitecture};
                architecture = hostArchitecture;
                inherit sigiro;
              };
            }
            # NixOS VM tests need KVM, which GitHub offers only on x86_64 runners.
            # The Workers module is WebAssembly, the same on every system: one
            # system builds and tests it.
            // lib.optionalAttrs (system == "x86_64-linux") {
              ducklings-workers =
                pkgs.runCommand "ducklings-workers-smoke" { nativeBuildInputs = [ pkgs.nodejs_24 ]; }
                  ''
                    node ${./nix/ducklings-workers-smoke.mjs} ${ducklings-workers} ${ducklings-workers.gatekeeperVersion}
                    touch "$out"
                  '';
              nixos-module = pkgs.callPackage ./nix/nixos-test.nix {
                module = self.nixosModules.default;
              };
            };

          devShells = {
            javascript = pkgs.mkShell {
              packages = javascriptPackages;
            };
            default = pkgs.mkShell {
              packages = devPackages;
              # Builds go through `nix build`; this env serves one-off cargo use.
              env = devEnv;
            };
          }
          // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            mold = linkerShell "mold";
            wild = linkerShell "wild";
          };

          formatter = pkgs.nixfmt;
        };

      bySystem = lib.genAttrs systems perSystem;
    in
    {
      packages = lib.mapAttrs (_: s: s.packages) bySystem;
      checks = lib.mapAttrs (_: s: s.checks) bySystem;
      devShells = lib.mapAttrs (_: s: s.devShells) bySystem;
      formatter = lib.mapAttrs (_: s: s.formatter) bySystem;

      # `services.sigiro` (nix/nixos-module.nix).
      nixosModules = {
        default = self.nixosModules.sigiro;
        sigiro = import ./nix/nixos-module.nix { inherit self; };
      };

      # `services.sigiro` as a per-user service (nix/home-manager-module.nix).
      homeManagerModules = {
        default = self.homeManagerModules.sigiro;
        sigiro = import ./nix/home-manager-module.nix { inherit self; };
      };
    };
}
