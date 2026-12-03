# Local services, run by process-compose with every tool from nixpkgs (no
# Docker):
#
# * `dev-services`: RustFS on 127.0.0.1:9000 (console 9001, keys
#   `rustfsadmin`) with the `sigiro` bucket, for running sigiro with
#   `SIGIRO_S3_*`. State lives in `.dev/` (gitignored); delete it to start over.
{
  lib,
  writeShellApplication,
  writeText,
  coreutils,
  rustfs-cli,
  process-compose,
  rustfs,
}:
let
  rc = "${rustfs-cli}/bin/rc";

  rustfsServer = writeShellApplication {
    name = "sigiro-dev-rustfs";
    runtimeInputs = [ coreutils ];
    text = ''
      mkdir -p "$SIGIRO_DEV_DIR/rustfs"
      exec ${lib.getExe rustfs} server --address 127.0.0.1:9000 \
        --console-enable --console-address 127.0.0.1:9001 "$SIGIRO_DEV_DIR/rustfs"
    '';
  };

  devConfig = writeText "sigiro-dev-services.yaml" (
    builtins.toJSON {
      version = "0.5";
      processes = {
        rustfs = {
          command = lib.getExe rustfsServer;
          environment = [
            "RUSTFS_ACCESS_KEY=rustfsadmin"
            "RUSTFS_SECRET_KEY=rustfsadmin"
          ];
          readiness_probe = {
            http_get = {
              host = "127.0.0.1";
              port = 9000;
              path = "/health/ready";
            };
            period_seconds = 1;
            failure_threshold = 60;
          };
        };
        bucket = {
          # RustFS's own client, with its alias file kept in .dev/rc.
          command = ''
            export HOME=$SIGIRO_DEV_DIR/rc XDG_CONFIG_HOME=$SIGIRO_DEV_DIR/rc &&
            mkdir -p "$HOME" &&
            ${rc} alias set local http://127.0.0.1:9000 rustfsadmin rustfsadmin &&
            ${rc} bucket create --ignore-existing local/sigiro
          '';
          depends_on.rustfs.condition = "process_healthy";
        };
      };
    }
  );
in
{
  dev-services = writeShellApplication {
    name = "dev-services";
    runtimeInputs = [ coreutils ];
    text = ''
      repo=$(pwd)
      export SIGIRO_DEV_DIR=''${SIGIRO_DEV_DIR:-$repo/.dev}
      echo "objects: http://127.0.0.1:9000 bucket sigiro (rustfsadmin/rustfsadmin)"
      # Plain log output, no TUI and no control port; `--tui` brings it back.
      exec ${lib.getExe process-compose} up --config ${devConfig} --no-server --tui=false "$@"
    '';
  };
}
