# The hosted Query worker's DuckDB (cloud/query): the @ducklings/workers
# module, rebuilt with the gatekeeper and icu extensions compiled in, so the
# Workers enforce the same query policy as `sigiro serve` and handle
# TIMESTAMPTZ the same way.
#
# Every pin it can share comes from the native archive (`duckdb`, built by
# duckdb-static with `communityExtensions = [ "gatekeeper" ]`): the DuckDB and
# httpfs sources, and gatekeeper's source and release tag. The Workers and the
# native binary therefore link the same releases, pinned in one place. The
# ducklings source supplies only its build script, patches and C glue; its
# DUCKDB_VERSION must be the native one. ducklings itself pins no gatekeeper:
# DUCKLINGS_EXTRA_EXTENSIONS adds it to this build only.
#
# Built offline with nixpkgs' Emscripten, then placed in the published 2.0.0
# TypeScript wrapper, which this build does not change; only the module and its
# Emscripten glue, which must come from one build, are replaced.
{
  lib,
  stdenv,
  fetchFromGitHub,
  fetchurl,
  emscripten,
  cmake,
  gnumake,
  python3,
  binaryen,
  git,
  jq,
  perl,
  ducklings,
  duckdb,
}:
let
  gatekeeper = duckdb.extensions.gatekeeper;

  makefileVersion = lib.head (
    builtins.match ".*\nDUCKDB_VERSION := ([^\n]+)\n.*" (builtins.readFile "${ducklings}/Makefile")
  );

  deps = {
    duckdb = duckdb.src;
    duckdb-httpfs = duckdb.extensions.httpfs.src;
    # ducklings' deps/nanoarrow gitlink (apache-arrow-nanoarrow-0.9.0).
    nanoarrow = fetchFromGitHub {
      owner = "apache";
      repo = "arrow-nanoarrow";
      rev = "9fad80292360d0f3978264c11ba865ccc94020d8";
      hash = "sha256-ALKlQnL5z4pvIooiex1Og40BkNLakUjQzzx0gPMTuuE=";
    };
  };

  wrapper = fetchurl {
    url = "https://registry.npmjs.org/@ducklings/workers/-/workers-2.0.0.tgz";
    hash = "sha256-MGaluNGXKPbLnQ82WBa6PWIxCZ4/7XilGx/Xs1YXBBo=";
  };
in
assert lib.assertMsg (
  makefileVersion == "v${duckdb.version}"
) "ducklings builds DuckDB ${makefileVersion}, the native archive v${duckdb.version}";
stdenv.mkDerivation {
  pname = "ducklings-workers-gatekeeper";
  version = duckdb.version;

  src = ducklings;

  nativeBuildInputs = [
    emscripten
    cmake
    gnumake
    python3
    binaryen
    git
    jq
    perl
  ];

  # build-duckdb.sh runs emcmake itself.
  dontUseCmakeConfigure = true;

  postUnpack = ''
    mkdir -p "$sourceRoot/deps"
  ''
  + lib.concatStrings (
    lib.mapAttrsToList (name: src: ''
      rm -rf "$sourceRoot/deps/${name}"
      cp -r --no-preserve=mode ${src} "$sourceRoot/deps/${name}"
    '') deps
  )
  + ''
    cp -r --no-preserve=mode ${gatekeeper.src} gatekeeper
  '';

  preBuild = ''
    export HOME="$TMPDIR"
    export EM_CACHE="$TMPDIR/emcache"
    cp -r --no-preserve=mode ${emscripten}/share/emscripten/cache "$EM_CACHE"
    patchShebangs scripts
  '';

  buildPhase = ''
    runHook preBuild
    # nixpkgs' Emscripten, not the SDK the build script is validated against.
    DUCKLINGS_EMSDK_VERSION=${emscripten.version} \
    DUCKLINGS_SKIP_VCPKG=1 \
    DUCKLINGS_WORKERS_JSON=1 \
    DUCKLINGS_WORKERS_ICU=1 \
    DUCKLINGS_EXTRA_EXTENSIONS="gatekeeper=$NIX_BUILD_TOP/gatekeeper@${gatekeeper.version}" \
    DUCKLINGS_BUILD_JOBS="$NIX_BUILD_CORES" \
      bash scripts/build-duckdb.sh workers
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall
    tar xzf ${wrapper}
    cp dist/duckdb-workers.js dist/duckdb-workers.wasm package/dist/wasm/
    jq --arg v "${duckdb.version}-gatekeeper.${lib.removePrefix "v" gatekeeper.version}" \
      '.version = $v' package/package.json > package.json.new
    mv package.json.new package/package.json
    cp -r package "$out"
    runHook postInstall
  '';

  passthru.gatekeeperVersion = gatekeeper.version;

  meta = {
    description = "DuckDB for Cloudflare Workers with the gatekeeper and icu extensions compiled in";
    homepage = "https://github.com/akshatagarwl/ducklings";
    license = lib.licenses.mit;
  };
}
