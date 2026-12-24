# Boots the NixOS module (nix/nixos-module.nix) in VMs: `server` keeps the
# loopback default, `exposed` binds every interface on a non-default port with
# the firewall open, and a login shell's client commands must still find it.
# Checks readiness, the bind boundary, OTLP ingest and SQL, persistence across
# a restart, the data directory's ownership, and telemetry sources: a syslog
# receiver from `services.sigiro.sources`, checked at build time, stores what
# it receives.
{ testers, module }:
testers.runNixOSTest {
  name = "sigiro-nixos-module";

  defaults =
    { pkgs, ... }:
    {
      imports = [ module ];
      environment.systemPackages = [ pkgs.curl ];
    };

  nodes = {
    server = {
      services.sigiro = {
        enable = true;
        settings.SIGIRO_RETENTION_DAYS = 7;
        sources = {
          version = "otel_dataflow/v1";
          engine = { };
          policies.resources.core_allocation = {
            type = "core_count";
            count = 1;
          };
          groups.default.pipelines.syslog = {
            nodes = {
              syslog = {
                type = "receiver:syslog_cef";
                config.protocol.udp.listening_addr = "127.0.0.1:5514";
              };
              store.type = "urn:sigiro:exporter:store";
            };
            connections = [
              {
                from = "syslog";
                to = "store";
              }
            ];
          };
        };
      };
    };
    exposed = {
      services.sigiro = {
        enable = true;
        bind = "0.0.0.0";
        port = 19999;
        openFirewall = true;
      };
    };
  };

  testScript = ''
    import json
    import time

    start_all()
    for machine in (server, exposed):
        machine.wait_for_unit("sigiro.service")
        # A login shell, so the module's SIGIRO_ENDPOINT session variable
        # applies; `exposed` is not on the client's default port.
        machine.wait_until_succeeds("bash -lc 'sigiro healthcheck'", timeout=120)

    with subtest("client commands follow a non-default port"):
        exposed.succeed("bash -lc 'test \"$SIGIRO_ENDPOINT\" = http://127.0.0.1:19999'")
        # Read the whole output: `grep -q` closes the pipe on the first match,
        # and sigiro then panics writing the rest (exit 101) under pipefail.
        assert "127.0.0.1:19999" in exposed.succeed("bash -lc 'sigiro status'")

    with subtest("the default bind stays on loopback"):
        server.succeed("ss -ltnH | grep -q '127.0.0.1:9999'")
        server.fail("ss -ltnH | grep -E -q '(0.0.0.0|\\*|\\[::\\]):9999'")
        exposed.fail("curl --silent --fail --max-time 5 http://server:9999/health")

    with subtest("an explicit bind with openFirewall is reachable"):
        server.succeed("curl --silent --fail --max-time 5 http://exposed:19999/health")
        server.succeed("curl --silent --fail --max-time 5 -o /dev/null http://exposed:19999/dashboard/")

    with subtest("settings reach the service"):
        server.succeed("systemctl show sigiro -p Environment | grep -q SIGIRO_RETENTION_DAYS=7")

    def count():
        out = server.succeed(
            "curl --silent --show-error --fail -H 'Content-Type: text/plain' "
            "--data \"SELECT count(*) AS row_count FROM sigiro_logs WHERE service_name = 'nixos-module'\" "
            "http://127.0.0.1:9999/v1/query"
        )
        return json.loads(out)[0]["row_count"]

    with subtest("OTLP ingest is queryable and survives a restart"):
        now = time.time_ns()
        payload = json.dumps({"resourceLogs": [{
            "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "nixos-module"}}]},
            "scopeLogs": [{"logRecords": [{"timeUnixNano": str(now), "body": {"stringValue": "hello"}}]}],
        }]})
        server.succeed(f"curl --silent --show-error --fail -H 'Content-Type: application/json' --data '{payload}' http://127.0.0.1:4318/v1/logs")
        for _ in range(30):
            if count() == 1:
                break
            time.sleep(1)
        assert count() == 1, "the ingested log is not queryable"
        server.systemctl("restart sigiro.service")
        server.wait_until_succeeds("sigiro healthcheck", timeout=120)
        assert count() == 1, "the log did not survive a restart"

    with subtest("telemetry sources store what their receivers get"):
        server.succeed("test \"$(stat -c %U:%a /var/lib/sigiro/sources.yaml)\" = sigiro:600")
        server.wait_until_succeeds("ss -lunH | grep -q '127.0.0.1:5514'", timeout=60)
        server.succeed("logger -d -n 127.0.0.1 -P 5514 --rfc5424 -t nixos-sources 'hello from syslog'")
        query = (
            "curl --silent --show-error --fail -H 'Content-Type: text/plain' "
            "--data \"SELECT count(*) AS row_count FROM sigiro_logs "
            "WHERE log_attributes->>'syslog.app_name' = 'nixos-sources'\" "
            "http://127.0.0.1:9999/v1/query"
        )
        for _ in range(30):
            if json.loads(server.succeed(query))[0]["row_count"] == 1:
                break
            time.sleep(1)
        assert json.loads(server.succeed(query))[0]["row_count"] == 1, "the syslog line was not stored"

    with subtest("the data directory belongs to the service user"):
        server.succeed("test \"$(stat -c %U:%G:%a /var/lib/sigiro)\" = sigiro:sigiro:750")
        server.succeed("test -z \"$(find /var/lib/sigiro ! -user sigiro)\"")
  '';
}
