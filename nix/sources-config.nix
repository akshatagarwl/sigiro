# The `services.sigiro.sources` option, shared by the NixOS and home-manager
# modules: an OTAP dataflow engine configuration (`otel_dataflow/v1`, the
# engine's own shape, written as Nix), and the YAML file built from it.
#
# The file is checked at build time with `sigiro sources check`, the same
# code `sigiro serve` runs before starting the pipelines, so a mistake (an
# unknown node type, a misspelled receiver option, an exporter other than
# sigiro's, a receiver on 0.0.0.0) fails the system build instead of the
# service. The check runs on a mode-600 copy the build user owns, so it
# passes the ownership rules the running service applies to its own copy.
{ lib, pkgs }:
let
  yaml = pkgs.formats.yaml { };
in
{
  option = lib.mkOption {
    type = lib.types.nullOr yaml.type;
    default = null;
    example = lib.literalExpression ''
      {
        version = "otel_dataflow/v1";
        engine = { };
        policies.resources.core_allocation = { type = "core_count"; count = 1; };
        groups.default.pipelines.syslog = {
          nodes = {
            syslog = {
              type = "receiver:syslog_cef";
              config.protocol.udp.listening_addr = "127.0.0.1:5514";
            };
            store.type = "urn:sigiro:exporter:store";
          };
          connections = [ { from = "syslog"; to = "store"; } ];
        };
      }
    '';
    description = ''
      Telemetry sources: OpenTelemetry receivers `sigiro serve` runs itself
      (syslog, Prometheus scrape, and on Linux file tailing and journald), as
      an OTAP dataflow engine configuration whose pipelines end in a
      `urn:sigiro:exporter:store` node. Checked with `sigiro sources check`
      when the configuration is built. `null` runs none.
    '';
  };

  # The checked YAML file for `sources`, built with `package`'s own checker.
  file =
    package: sources:
    pkgs.runCommand "sigiro-sources.yaml" { } ''
      install -m 600 ${yaml.generate "sigiro-sources-unchecked.yaml" sources} sources.yaml
      ${lib.getExe package} sources check "$PWD/sources.yaml"
      cp sources.yaml "$out"
    '';
}
