# The structural lint (sgconfig.yml, ast-grep/): the rules' own valid and
# invalid examples first, then a scan of the source that fails on any
# error-level finding. Its one rule today: no plain comments.
{
  lib,
  runCommand,
  ast-grep,
}:
let
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.intersection (lib.fileset.gitTracked ../.) (
      lib.fileset.unions [
        ../sgconfig.yml
        ../ast-grep
        (lib.fileset.fileFilter (
          file:
          lib.any file.hasExt [
            "rs"
            "ts"
            "tsx"
            "js"
            "jsx"
            "mjs"
          ]
        ) ../.)
      ]
    );
  };
in
runCommand "sigiro-ast-grep" { nativeBuildInputs = [ ast-grep ]; } ''
  cd ${src}
  ast-grep test --skip-snapshot-tests
  ast-grep scan --error
  touch $out
''
