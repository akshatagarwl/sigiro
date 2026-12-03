# Kani's proof harnesses (`#[cfg(kani)] mod proofs`): each property holds for
# every input, not only for the cases a test samples. They live in
# crates/sigiro-core, whose dependencies Kani can compile (the binary's
# `backtrace` cannot be) and which compiles in about two minutes.
{
  lib,
  stdenv,
  craneLib,
  writeShellScriptBin,
  kani,
  src,
  version,
}:
craneLib.mkCargoDerivation {
  inherit src version;
  pname = "sigiro-kani";
  # Kani compiles with its own rustc, so crane's dependency artifacts do not apply.
  cargoArtifacts = null;
  doInstallCargoArtifacts = false;
  nativeBuildInputs = [
    kani
  ]
  # CBMC's goto-cc preprocesses Kani's C library with `gcc`, which Kani's
  # wrapper lacks on macOS, where the C compiler is clang (reported on
  # NixOS/nixpkgs#596902).
  ++ lib.optional stdenv.hostPlatform.isDarwin (
    writeShellScriptBin "gcc" ''exec ${stdenv.cc}/bin/cc "$@"''
  );
  # Each harness takes about a second; a minute means one has stopped
  # converging (CONTRIBUTING.md).
  buildPhaseCargoCommand = ''
    cargo kani --package sigiro-core -Z unstable-options --harness-timeout 60s \
      -j $NIX_BUILD_CORES --output-format terse
  '';
  installPhaseCommand = ''
    touch "$out"
  '';
}
