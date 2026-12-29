# NixOS VM test of the fleet role (spec/fleetd/supervision.md, "Process and
# files"; fleetd/model-proxy.md; agentd/vm.md, "Integrations"). Three nodes:
# - `fleet` runs the daffy module with role fleet: the real fleetd.service.
# - `pm` runs it with role agent and the default daffy.fleetdUrl, so agentd
#   reaches the real fleetd as on exe.dev: definition sync, replication and
#   model calls (provider.base_url is fleetd's proxy).
# - `edge` stands in for exe.dev's integration host 169.254.169.254: DNS for
#   *.int.exe.xyz, and nginx for the `fleetd` peer integration (it sets
#   X-Exedev-Source-Vm to the source VM's name, and drops one a client sends)
#   and for the `llm` integration (fleet VM only), whose upstream is the
#   scripted model of fake_fleet.py, and for the `notify` integration (fleet
#   VM only), whose recorder fake_notify.py keeps each push, and for the
#   `mcp` http-proxy integration (fleet VM only), a tool backend that
#   fake_mcp.py serves (fleetd/gateway.md). The edge is its own node: the agent VM's skuid rule rejects replies from a host on
#   loopback. As exe.dev's, the fleetd integration answers https (with a
#   test CA that pm and fleet trust), and plain http only with a 301.
{ pkgs, daffy, module }:
let
  edgeIp = "169.254.169.254";
  buildKey = "daffy-builds-1:41alMp1khAJhsR9CWB6bWBklUutIxphgVXoLh4OLmaY=";
  # The model as the fleet VM's `llm` integration serves it.
  upstreamPort = 9000;
  # The `notify` integration's recorder: one file per push.
  notifyPort = 9001;
  # The `mcp` integration's MCP server: the fake tool backend.
  mcpPort = 9002;
  text = ''
    name = "pm"
    identity = "You are the fleet VM test agent."
    model = "anthropic/claude-haiku-4.5"
    provider.upstream = "amazon-bedrock"
    provider.base_url = "https://fleetd.int.exe.xyz/v1"
    tools.workdir = "/home/agent"
    state.path = "/home/agent/state.md"
    tools.enabled = ["read", "write", "edit", "bash", "codemode", "search_tools"]
  '';
  definition = pkgs.writeText "pm.toml" text;
  # The edge's TLS: a test CA and its cert for fleetd.int.exe.xyz.
  tls = import ./edge-tls.nix { inherit pkgs; };
  # Version 2: one field more.
  definition2 = pkgs.writeText "pm-2.toml" (text + ''
    loop.stop_grace = "10s"
  '');
  # Every daffy.fleet.* option but publicUrl and dashboardUrl, set off its
  # default; the test checks each reaches fleetd's ExecStart as its flag.
  fleetOptions = {
    upstream = { flag = "--upstream"; value = "http://llm.int.exe.xyz/openrouter/v1/messages"; };
    replicaWait = { flag = "--replica-wait"; value = "10s"; };
    vmPoll = { flag = "--vm-poll"; value = "30s"; };
    silentAfter = { flag = "--silent-after"; value = "2m"; };
    alertQuiet = { flag = "--alert-quiet"; value = "5m"; };
    providerDownAfter = { flag = "--provider-down-after"; value = "1m"; };
    slackUrl = { flag = "--slack-url"; value = "http://slack.example.com"; };
    exeApiUrl = { flag = "--exe-api-url"; value = "http://daffy-exe-api.int.exe.xyz"; };
    notifyUrl = { flag = "--notify-url"; value = "http://notify.int.exe.xyz/"; };
    diskAlert = { flag = "--disk-alert"; value = "20%"; };
    operators = { flag = "--operators"; value = [ "usr-op" "usr-two" ]; };
    dashboardPageEvents = { flag = "--dashboard-page-events"; value = 50; };
    dashboardPing = { flag = "--dashboard-ping"; value = "5s"; };
    dashboardFileMax = { flag = "--dashboard-file-max"; value = "128KB"; };
    dashboardDirMax = { flag = "--dashboard-dir-max"; value = 500; };
    dashboardMaxText = { flag = "--dashboard-max-text"; value = "32KB"; };
    dashboardClampLines = { flag = "--dashboard-clamp-lines"; value = 9; };
    dashboardPageRows = { flag = "--dashboard-page-rows"; value = 25; };
    dashboardJsonCollapse = { flag = "--dashboard-json-collapse"; value = "2KB"; };
    gatewayCallTimeout = { flag = "--gateway-call-timeout"; value = "90s"; };
    gatewayMaxResult = { flag = "--gateway-max-result"; value = "128KB"; };
    gatewayRefreshEvery = { flag = "--gateway-refresh-every"; value = "12h"; };
    gatewayBackendHosts = { flag = "--gateway-backend-hosts"; value = [ "*.int.exe.xyz" "mcp.test" ]; };
    fleetToolsMaxRows = { flag = "--fleet-tools-max-rows"; value = 50; };
  };
  arg = v: if builtins.isList v then pkgs.lib.concatStringsSep "," v else toString v;
  flags = builtins.toJSON (pkgs.lib.mapAttrsToList (_: o: "${o.flag} ${arg o.value}") fleetOptions);
  common = {
    fleetVm = "my-fleet";
    inherit buildKey;
    buildsRepo = "example/daffy";
    package = daffy;
  };
in
pkgs.testers.runNixOSTest {
  # A hung test fails in 15 min, not the driver default of 1 h (daffy-644710).
  globalTimeout = 900;
  name = "daffy-fleet";

  nodes.edge = { nodes, ... }: {
    networking.firewall.enable = false;
    services.dnsmasq = {
      enable = true;
      resolveLocalQueries = false;
      settings = {
        no-resolv = true;
        address = [ "/int.exe.xyz/${edgeIp}" ];
      };
    };
    services.nginx = {
      enable = true;
      # The source VM of a peer request, by its address; any other host gets
      # no header (an empty value sends none and still drops the client's).
      appendHttpConfig = ''
        map $remote_addr $source_vm {
          default "";
          ${nodes.pm.networking.primaryIPAddress} pm;
        }
      '';
      virtualHosts."_" = {
        default = true;
        locations."/".return = "404";
      };
      virtualHosts."fleetd.int.exe.xyz" = {
        onlySSL = true;
        sslCertificate = "${tls}/fleetd.pem";
        sslCertificateKey = "${tls}/fleetd.key";
        locations."/" = {
          proxyPass = "http://${nodes.fleet.networking.primaryIPAddress}:8000";
          extraConfig = ''
            proxy_set_header X-Exedev-Source-Vm $source_vm;
            proxy_http_version 1.1;
            proxy_buffering off;
            proxy_read_timeout 10m;
            client_max_body_size 64m;
          '';
        };
      };
      # Plain http, as exe.dev answers it.
      virtualHosts."fleetd.int.exe.xyz-http" = {
        serverName = "fleetd.int.exe.xyz";
        locations."/".return = "301 https://$host$request_uri";
      };
      virtualHosts."llm.int.exe.xyz".locations."= /openrouter/v1/messages" = {
        proxyPass = "http://127.0.0.1:${toString upstreamPort}";
        extraConfig = ''
          allow ${nodes.fleet.networking.primaryIPAddress};
          deny all;
          proxy_http_version 1.1;
          proxy_buffering off;
          proxy_read_timeout 10m;
        '';
      };
      virtualHosts."notify.int.exe.xyz".locations."= /" = {
        proxyPass = "http://127.0.0.1:${toString notifyPort}";
        extraConfig = ''
          allow ${nodes.fleet.networking.primaryIPAddress};
          deny all;
        '';
      };
      # As exe.dev's http-proxy: method, body, status and Mcp-Session-Id
      # pass both ways, and an SSE answer streams.
      virtualHosts."mcp.int.exe.xyz".locations."= /mcp" = {
        proxyPass = "http://127.0.0.1:${toString mcpPort}";
        extraConfig = ''
          allow ${nodes.fleet.networking.primaryIPAddress};
          deny all;
          proxy_http_version 1.1;
          proxy_buffering off;
          proxy_read_timeout 10m;
        '';
      };
    };
    systemd.services.fake-mcp = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_mcp.py} ${toString mcpPort} /var/lib/fake/mcp";
    };
    systemd.services.fake-notify = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_notify.py} ${toString notifyPort} /var/lib/fake/notify";
    };
    # Only its POST .../messages is reached (nginx routes no other path).
    systemd.services.fake-model = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_fleet.py} ${toString upstreamPort} ${definition} /var/lib/fake/requests /nonexistent";
    };
  };

  nodes.fleet = {
    imports = [ module ];
    daffy = common // {
      role = "fleet";
      fleet = builtins.mapAttrs (_: o: o.value) fleetOptions;
    };
    networking.nameservers = [ edgeIp ];
    security.pki.certificateFiles = [ "${tls}/ca.pem" ];
    environment.systemPackages = [ pkgs.jq ];
  };

  nodes.pm = {
    imports = [ module ];
    daffy = common // { role = "agent"; };
    virtualisation.memorySize = 1536;
    networking.nameservers = [ edgeIp ];
    security.pki.certificateFiles = [ "${tls}/ca.pem" ];
  };

  testScript = { nodes, ... }: ''
    import base64, contextlib, json, shlex
    import datetime as dt

    DATA = "/var/lib/fleetd"
    UP = "/var/lib/fake/requests"
    NOTE = "/var/lib/fake/notify"
    FLAGS = json.loads('${flags}')

    def secs(n):
        return dt.timedelta(seconds=n)

    def op(args):
        """daffy as the operator on the fleet VM (default --fleet)."""
        return fleet.succeed(f"runuser -u exedev -- daffy {args}")

    def op_json(args):
        return json.loads(op(f"--json {args}"))

    def stat(path):
        return fleet.succeed(f"stat -c '%U:%G %a' {path}").strip()

    def prop(m, unit, p):
        return m.succeed(f"systemctl show -p {p} --value {unit}").strip()

    def started():
        """fleetd_started events in fleetd's log."""
        return [e for e in op_json("fleet log")["events"] if e["kind"] == "fleetd_started"]

    def code(m, path, header=""):
        """HTTP status and body of a GET from `m`."""
        out = m.succeed(f"curl -sS -o /tmp/body -w '%{{http_code}}' {header} {shlex.quote(path)}; echo; cat /tmp/body")
        status, _, body = out.partition("\n")
        return int(status), body

    DEF = "/var/lib/daffy/definition.toml"

    def wait_version(n, timeout=10):
        """Waits until pm's definition.toml has fleetd's stamp `version = n`:
        its own line, after `name` (fleetd/definitions.md), not line 1.
        Prints the file if it never does."""
        try:
            pm.wait_until_succeeds(f"grep -qx 'version = {n}' {DEF}", timeout=secs(timeout))
        except Exception:
            print(pm.succeed(f"cat {DEF}"))
            raise

    def agent(args):
        """daffy as the operator on the agent VM."""
        return pm.succeed(f"runuser -u exedev -- daffy {args}")

    def last_seq():
        return int(agent("log").strip().splitlines()[-1].split()[1])

    def replicated():
        """Waits until fleetd's replica of pm has every event; returns pm's view."""
        seq = last_seq()
        fleet.wait_until_succeeds(
            f"runuser -u exedev -- daffy --json fleet status pm | jq -e '.replicated_seq >= {seq}'",
            timeout=secs(60))
        return op_json("fleet status pm")

    def upstream_calls():
        return int(edge.succeed(f"ls {UP} | wc -l").strip())

    def tool(name, args):
        """One tool step on pm through fleetd's proxy: two model calls upstream."""
        n = upstream_calls()
        call = json.dumps({"name": name, "input": args}).encode()
        agent("send TOOL:" + base64.urlsafe_b64encode(call).decode().rstrip("="))
        edge.wait_until_succeeds(f"test -e {UP}/{n + 2}.json", timeout=secs(90))
        pm.wait_until_succeeds("runuser -u exedev -- daffy status | grep -x 'activity: idle'", timeout=secs(30))

    def dump():
        """What a failed subtest leaves to read: each node's daffy units."""
        for m, units in [
            (pm, ["agentd", "'daffy-*'"]),
            (fleet, ["fleetd", "'daffy-*'"]),
            (edge, ["nginx", "fake-model", "fake-notify", "fake-mcp"]),
        ]:
            for cmd in [
                "journalctl --no-pager -n 200 " + " ".join(f"-u {u}" for u in units),
                "systemctl status --no-pager --full " + " ".join(units),
            ]:
                _, out = m.execute(f"{cmd} 2>&1")
                print(f"--- {m.name}: {cmd}\n{out}")

    @contextlib.contextmanager
    def check(name):
        """A subtest that, when it fails, dumps the units before it ends."""
        with subtest(name):
            try:
                yield
            except BaseException:
                dump()
                raise

    start_all()
    # The test network's addresses are the driver's; add the edge's here.
    # network.target does not wait for eth1 to be up, and a route over a
    # down link fails ("Device for nexthop is not up"): wait for the link.
    for m in (edge, fleet, pm):
        m.wait_for_unit("network.target")
        m.wait_until_succeeds("ip -o link show dev eth1 up | grep -q eth1")
    edge.succeed("ip addr replace ${edgeIp}/32 dev eth1")
    for m in (fleet, pm):
        m.succeed("ip route replace ${edgeIp}/32 dev eth1")
    edge.wait_for_unit("dnsmasq.service")
    edge.wait_for_unit("nginx.service")
    edge.wait_for_open_port(${toString upstreamPort})
    edge.wait_for_open_port(${toString notifyPort})
    edge.wait_for_open_port(${toString mcpPort})

    with check("fleetd starts from the image config"):
        fleet.wait_for_unit("fleetd.service")
        fleet.wait_for_open_port(8000)
        fleet.wait_for_open_port(8001)
        assert prop(fleet, "fleetd", "User") == "fleetd"
        assert prop(fleet, "fleetd", "Group") == "daffy-op"
        assert prop(fleet, "fleetd", "Restart") == "always"
        cmd = prop(fleet, "fleetd", "ExecStart")
        expected = FLAGS + [
            "--data /var/lib/fleetd", "--listen 0.0.0.0:8000", "--public-listen 0.0.0.0:8001",
            "--operator exedev", "--public-url https://my-fleet.exe.xyz",
            "--dashboard-url https://my-fleet.exe.xyz:8000",
        ]
        for f in expected:
            assert f in cmd, (f, cmd)
        assert len(started()) == 1

    with check("the data directory, fleet.db and fleetd.sock have the spec's owners and modes"):
        assert stat(DATA) == "fleetd:daffy-op 710", stat(DATA)
        assert stat(f"{DATA}/fleet.db") == "fleetd:daffy-op 600", stat(f"{DATA}/fleet.db")
        assert stat(f"{DATA}/fleetd.sock") == "fleetd:daffy-op 660", stat(f"{DATA}/fleetd.sock")
        assert stat(f"{DATA}/fleetd.lock").startswith("fleetd:"), stat(f"{DATA}/fleetd.lock")
        fleet.fail("runuser -u exedev -- cat /var/lib/fleetd/fleet.db > /dev/null")

    with check("exedev runs daffy fleet and daffy def; every other uid gets not_operator"):
        assert op("fleet status").startswith("kill switch off  fleet budget off"), op("fleet status")
        out = op("def add pm ${definition}")
        assert out.startswith("v1 (sha256:"), out
        assert "version = 1" in op("def show pm")
        for who in ["", "runuser -u fleetd -- ", "runuser -u nobody -- "]:
            rc, out = fleet.execute(f"{who}daffy fleet status 2>&1")
            assert rc == 1 and "without sudo" in out, (who, rc, out)
            rc, out = fleet.execute(f"{who}daffy --json def show pm")
            assert rc == 1 and json.loads(out)["code"] == "not_operator", (who, rc, out)

    with check("port 8000: no /v1/ path answers a request without X-Exedev-Source-Vm"):
        f = "http://${nodes.fleet.networking.primaryIPAddress}"
        for path in ["/v1/definition?after=0&wait=0", "/v1/replica/state", "/v1/control?wait=0", "/v1/nope", "/v1"]:
            status, body = code(edge, f"{f}:8000{path}")
            assert status == 401 and "no_caller" in body, (path, status, body)
        status, body = code(edge, f"{f}:8000/v1/messages", "-X POST --data-binary '{}'")
        assert status == 401, (status, body)
        status, body = code(edge, f"{f}:8000/v1/definition?after=0&wait=0", "-H 'X-Exedev-Source-Vm: ghost'")
        assert status == 404 and "not_found" in body, (status, body)
        status, body = code(edge, f"{f}:8000/v1/definition?after=0&wait=0", "-H 'X-Exedev-Source-Vm: pm'")
        assert status == 200 and json.loads(body)["version"] == 1, (status, body)
        # Port 8000 has no Slack route: a person with no login gets the 401
        # page (fleetd/auth.md, "Answers"), an operator the 404.
        status, body = code(edge, f"{f}:8000/slack/oauth")
        assert status == 401 and "No exe.dev login" in body, (status, body)
        status, body = code(edge, f"{f}:8000/slack/oauth", "-H 'X-Exedev-Userid: usr-op'")
        assert status == 404, (status, body)
        # The stand-in edge, as exe.dev's: a header from the client is dropped.
        status, body = code(fleet, "https://fleetd.int.exe.xyz/v1/definition?after=0&wait=0", "-H 'X-Exedev-Source-Vm: pm'")
        assert status == 401, (status, body)
        # Plain http gets only a redirect, as on exe.dev (daffy-06c3).
        status, _ = code(fleet, "http://fleetd.int.exe.xyz/v1/definition?after=0&wait=0")
        assert status == 301, status

    with check("port 8000: a person gets the dashboard only as an operator (fleetd/auth.md)"):
        f = "http://${nodes.fleet.networking.primaryIPAddress}:8000"
        op_h = "-H 'X-Exedev-Userid: usr-op' -H 'X-Exedev-Email: op@example.com'"
        for path in ["/", "/agents/pm", "/agents/pm/context/files?path=/home/agent"]:
            status, body = code(edge, f"{f}{path}")
            assert status == 401 and "No exe.dev login" in body, (path, status, body)
            assert "/agents/pm\"" not in body and "agent-pm" not in body, (path, body)
            status, body = code(edge, f"{f}{path}", "-H 'X-Exedev-Userid: usr-stranger'")
            assert status == 403 and "usr-stranger" in body and "daffy.fleet.operators" in body, (path, status, body)
            assert "/agents/pm\"" not in body and "agent-pm" not in body, (path, body)
        status, body = code(edge, f"{f}/", op_h)
        assert status == 200 and 'id="agent-pm"' in body, (status, body)
        # The stylesheet is open to every person; an agent VM gets no dashboard path.
        status, _ = code(edge, f"{f}/static/daffy.css")
        assert status == 200, status
        status, body = code(edge, f"{f}/", f"{op_h} -H 'X-Exedev-Source-Vm: pm'")
        assert status == 403 and "agent_not_allowed" in body, (status, body)
        # A write from another site changes nothing; from the dashboard's origin it does.
        post = f"-X POST {op_h} --data usd=7.50"
        status, body = code(edge, f"{f}/fleet/budget", f"{post} -H 'Origin: https://other.exe.xyz'")
        assert status == 403 and "cross_site" in body, (status, body)
        assert op("fleet status").startswith("kill switch off  fleet budget off"), op("fleet status")
        status, _ = code(edge, f"{f}/fleet/budget", f"{post} -H 'Origin: https://my-fleet.exe.xyz:8000'")
        assert status == 303, status
        assert op("fleet status").startswith("kill switch off  fleet budget $7.50"), op("fleet status")
        assert "dashboard:op@example.com" in op("fleet log"), op("fleet log")

    with check("port 8001 serves only the public routes"):
        f = "http://${nodes.fleet.networking.primaryIPAddress}:8001"
        status, _ = code(edge, f"{f}/v1/definition?after=0&wait=0", "-H 'X-Exedev-Source-Vm: pm'")
        assert status == 404, status
        status, body = code(edge, f"{f}/slack/oauth")
        assert status == 400 and "install link is not valid" in body, (status, body)
        status, body = code(edge, f"{f}/slack/events/pm", "-X POST --data-binary '{}'")
        assert status == 404 and "no Slack app here" in body, (status, body)

    with check("an agent VM provisions from the real fleetd through the edge"):
        pm.wait_for_unit("multi-user.target")
        pm.succeed("daffy-provision")
        pm.wait_for_unit("agentd.service")
        assert "--fleetd https://fleetd.int.exe.xyz" in prop(pm, "agentd", "ExecStart")
        # daffy-provision and daffy-restore reach fleetd by daffy.fleetdUrl: https (daffy-9b04).
        for script in ["daffy-provision", "daffy-restore"]:
            pm.succeed(f"grep -Eqx \"fleetd_url='?https://fleetd.int.exe.xyz'?\" $(command -v {script})")
        wait_version(1)
        # On CI agentd answers in under 1 s. A 30 s timeout here was a bug,
        # never nested-virt slowness: agentd hung on a held stderr lock and
        # never answered (daffy-e201, daffy-11ed). Do not raise the wait.
        pm.wait_until_succeeds("runuser -u exedev -- daffy status | grep -q pm", timeout=secs(30))

    with check("replication: pm's log reaches fleetd's replica"):
        view = replicated()
        assert view["running"] == 1 and view["latest"] == 1, view
        replica = stat(f"{DATA}/replicas/pm.db")
        assert replica.startswith("fleetd:") and replica.endswith(" 600"), replica
        assert "(running)" in op("def log pm"), op("def log pm")

    with check("definition sync: daffy def push reaches pm, which loads it"):
        assert op("def push pm ${definition2} -m 'vm test'").startswith("v2 ")
        wait_version(2, timeout=90)
        fleet.wait_until_succeeds(
            "runuser -u exedev -- daffy def log pm | grep -E '^v2 .*\\(running\\)$'", timeout=secs(60))

    with check("model proxy: pm's calls go through fleetd to the llm integration, byte for byte"):
        tool("bash", {"command": "echo via-proxy > /home/agent/proxy.txt"})
        assert pm.succeed("cat /home/agent/proxy.txt").strip() == "via-proxy"
        events = json.loads(agent("--json log --kinds step_started"))["events"]
        hashes = {e["payload"]["input"]["request_hash"] for e in events
                  if isinstance(e["payload"]["input"], dict) and "request_hash" in e["payload"]["input"]}
        n = upstream_calls()
        assert n >= 2, n
        for i in range(1, n + 1):
            got = "sha256:" + edge.succeed(f"sha256sum {UP}/{i}.json").split()[0]
            assert got in hashes, (i, got, hashes)
        view = replicated()
        assert view["usage"]["calls"] >= 2 and view["usage"]["input_tokens"] >= 200, view

    with check("a fleetd restart loses no state"):
        op("fleet budget 12.50")
        before = replicated()
        log = op("def log pm")
        for how in ["systemctl restart fleetd", "systemctl kill -s KILL fleetd"]:
            pid = prop(fleet, "fleetd", "MainPID")
            fleet.succeed(how)
            fleet.wait_until_succeeds(
                f"[ \"$(systemctl show -p MainPID --value fleetd)\" != {pid} ] && systemctl is-active fleetd",
                timeout=secs(30))
            fleet.wait_until_succeeds("runuser -u exedev -- daffy fleet status", timeout=secs(30))
        assert len(started()) == 3, started()
        assert op("fleet status").startswith("kill switch off  fleet budget $12.50"), op("fleet status")
        assert op("def log pm") == log
        after = op_json("fleet status pm")
        for k in ["latest", "running"]:
            assert after[k] == before[k], (k, before, after)
        assert after["replicated_seq"] >= before["replicated_seq"], (before, after)
        assert after["usage"]["calls"] >= before["usage"]["calls"], (before, after)
        assert stat(f"{DATA}/fleetd.sock") == "fleetd:daffy-op 660", stat(f"{DATA}/fleetd.sock")

    with check("after the restarts, pm replicates and calls the model through fleetd again"):
        tool("bash", {"command": "echo after-restart > /home/agent/after.txt"})
        assert pm.succeed("cat /home/agent/after.txt").strip() == "after-restart"
        view = replicated()
        assert view["replicated_seq"] > before["replicated_seq"], (before, view)
        assert view["usage"]["calls"] >= before["usage"]["calls"] + 2, (before, view)

    def pm_events(*kinds):
        return json.loads(agent("--json log --kinds " + ",".join(kinds)))["events"]

    def paused_by():
        """Who paused pm, or None if its last pause was resumed."""
        last = (pm_events("agent_paused", "agent_resumed") or [None])[-1]
        return None if last is None or last["kind"] == "agent_resumed" else last["payload"]["by"]

    def wait_activity(a, timeout=60):
        pm.wait_until_succeeds(
            f"runuser -u exedev -- daffy status | grep -x 'activity: {a}'", timeout=secs(timeout))

    def wait_fleet_status(s):
        fleet.wait_until_succeeds(
            f"runuser -u exedev -- daffy --json fleet status pm | jq -e '.status == \"{s}\"'",
            timeout=secs(60))

    def applied():
        """How many commands pm has acked (fleetd's command_applied rows)."""
        return len([e for e in op_json("fleet log --agent pm")["events"] if e["kind"] == "command_applied"])

    def wait_applied(n):
        fleet.wait_until_succeeds(
            "runuser -u exedev -- daffy --json fleet log --agent pm"
            f" | jq -e '[.events[] | select(.kind == \"command_applied\")] | length >= {n}'",
            timeout=secs(60))

    def refusal():
        """A model call from pm through the edge, as agentd sends one:
        fleetd's status, x-daffy-refused and the refusal code."""
        out = pm.succeed(
            "curl -sS -D /tmp/h -o /tmp/b -w '%{http_code}' -X POST -H 'x-daffy-step: 1'"
            " --data-binary '{}' https://fleetd.int.exe.xyz/v1/messages;"
            " echo; grep -ic '^x-daffy-refused: 1' /tmp/h || true; cat /tmp/b")
        status, refused, body = out.split("\n", 2)
        code = json.loads(body).get("error", {}).get("code") if status == "403" else body
        return int(status), int(refused), code

    def send_tool(name, args):
        call = json.dumps({"name": name, "input": args}).encode()
        agent("send TOOL:" + base64.urlsafe_b64encode(call).decode().rstrip("="))

    with check("the kill switch pauses pm and refuses its model calls; unkill resumes it"):
        wait_activity("idle")
        n = applied()
        op("fleet kill --reason 'vm test'")
        wait_activity("paused")
        assert paused_by() == "fleetd", pm_events("agent_paused")
        wait_applied(n + 1)
        assert refusal() == (403, 1, "kill_switch"), refusal()
        assert op("fleet status").startswith("kill switch on"), op("fleet status")
        # A message waits: no step starts, so nothing goes upstream.
        calls = upstream_calls()
        send_tool("bash", {"command": "echo after-kill > /home/agent/kill.txt"})
        pm.sleep(5)
        assert upstream_calls() == calls, (calls, upstream_calls())
        pm.fail("test -e /home/agent/kill.txt")
        op("fleet unkill")
        edge.wait_until_succeeds(f"test -e {UP}/{calls + 2}.json", timeout=secs(90))
        wait_activity("idle", timeout=30)
        assert pm.succeed("cat /home/agent/kill.txt").strip() == "after-kill"
        assert paused_by() is None
        assert pm_events("agent_resumed")[-1]["payload"]["by"] == "fleetd", pm_events("agent_resumed")
        assert op("fleet status").startswith("kill switch off"), op("fleet status")

    with check("unkill does not resume a pause by the operator"):
        agent("pause 'operator test'")
        n = applied()
        op("fleet kill --reason 'vm test'")
        wait_applied(n + 1)
        op("fleet unkill")
        wait_applied(n + 2)
        assert paused_by() == "operator", pm_events("agent_paused", "agent_resumed")
        wait_activity("paused", timeout=5)
        agent("resume")
        wait_activity("idle")

    with check("daffy fleet hold pauses pm and refuses its model calls; release resumes it"):
        op("fleet hold pm --reason 'vm test'")
        wait_activity("paused")
        assert paused_by() == "fleetd", pm_events("agent_paused")
        wait_fleet_status("held")
        assert op_json("fleet status pm")["held"] is not None
        assert refusal() == (403, 1, "agent_stopped"), refusal()
        op("fleet release pm")
        wait_activity("idle")
        assert paused_by() is None
        wait_fleet_status("idle")
        tool("bash", {"command": "echo after-hold > /home/agent/hold.txt"})
        assert pm.succeed("cat /home/agent/hold.txt").strip() == "after-hold"

    def pushes():
        """The {"title", "body"} pushes the notify recorder got, oldest first."""
        names = edge.succeed(f"ls {NOTE}").split()
        nums = sorted(int(f.split(".")[0]) for f in names)
        return [json.loads(edge.succeed(f"cat {NOTE}/{i}.json")) for i in nums]

    def overwritten():
        return [p for p in pushes() if p["title"] == "daffy pm: definition_overwritten"]

    with check("an alert in pm's log reaches notify once, its delivery is pushed; a fleetd restart does not push it again"):
        # None yet: daffy-provision wrote fleetd's text byte for byte.
        assert overwritten() == [], pushes()
        # A hand edit before a restart: agentd writes fleetd's text again
        # and raises definition_overwritten (fleetd/definitions.md).
        pm.succeed(f"echo '# edited by hand' >> {DEF}")
        pm.succeed("systemctl restart agentd")
        edge.wait_until_succeeds(
            f"grep -qF '\"title\": \"daffy pm: definition_overwritten\"' {NOTE}/*.json", timeout=secs(90))
        got = overwritten()
        assert len(got) == 1 and "did not match fleetd version v2 " in got[0]["body"], got
        pm.fail(f"grep -q 'edited by hand' {DEF}")
        rows = [a for a in op_json("fleet alerts")["alerts"] if a["code"] == "definition_overwritten"]
        assert len(rows) == 1 and rows[0]["agent"] == "pm", rows
        # fleetd records the delivery after notify answers: pushed, one try.
        fleet.wait_until_succeeds(
            "runuser -u exedev -- daffy --json fleet alerts | jq -e '[.alerts[]"
            " | select(.code == \"definition_overwritten\")][0].delivery.state == \"pushed\"'",
            timeout=secs(30))
        d = [a for a in op_json("fleet alerts")["alerts"] if a["code"] == "definition_overwritten"][0]["delivery"]
        assert d["tries"] == 1 and d["error"] is None and d["at"] is not None, d
        # Each push is an alert row: title "daffy <agent or fleet>: <code>".
        sent = pushes()
        heads = {f"daffy {a['agent'] or 'fleet'}: {a['code']}" for a in op_json("fleet alerts")["alerts"]}
        for p in sent:
            assert p["title"] in heads, (p, heads)
        # As the real integration, the recorder refuses a text body (daffy-d644).
        status, body = code(fleet, "http://notify.int.exe.xyz/", "-X POST -H 'Content-Type: text/plain' --data-binary 'x'")
        assert status == 400 and "invalid JSON" in body, (status, body)
        assert pushes() == sent, (sent, pushes())
        fleet.succeed("systemctl restart fleetd")
        fleet.wait_until_succeeds("runuser -u exedev -- daffy fleet status", timeout=secs(30))
        fleet.sleep(5)
        assert overwritten() == got, (got, pushes())
        rows = [a for a in op_json("fleet alerts")["alerts"] if a["code"] == "definition_overwritten"]
        assert len(rows) == 1 and rows[0]["delivery"] == d, (rows, d)

    MCP = "/var/lib/fake/mcp"

    def tool_result(n):
        """The text of the tool_result that model request `n` carries."""
        last = json.loads(edge.succeed(f"cat {UP}/{n}.json"))["messages"][-1]
        for b in last["content"]:
            if b.get("type") == "tool_result":
                c = b["content"]
                return c if isinstance(c, str) else "".join(x.get("text", "") for x in c)
        raise AssertionError(last)

    def backend_calls():
        """The tool names the fake backend got, in order."""
        names = sorted((f for f in edge.succeed(f"ls {MCP}").split() if f.endswith(".json")),
                       key=lambda f: int(f.split(".")[0]))
        return [json.loads(edge.succeed(f"cat {MCP}/{f}"))["name"] for f in names]

    # The script: a granted call, one no grant covers, and one the backend
    # holds until the test releases it.
    SCRIPT = """
      const a = await execute("fake.echo", {text: "via-gateway"});
      console.log("echo " + JSON.stringify(a));
      try { await execute("fake.secret", {}); } catch (e) { console.log("refused " + e.code); }
      return await execute("fake.hold", {});
    """

    with check("gateway: daffy tools adds the fake MCP backend and grants pm two tools; search_tools shows them"):
        # backend add lists the backend's tools (both pages) through the
        # `mcp` integration before it keeps anything.
        added = op_json("tools backend add fake http://mcp.int.exe.xyz/mcp")
        assert added["tools"] == 3, added
        backend = [b for b in op_json("tools backends")["backends"] if b["name"] == "fake"]
        assert len(backend) == 1 and backend[0]["refreshed_at"] and backend[0]["error"] is None, backend
        assert backend_calls() == [], backend_calls()
        op("tools grant pm fake.echo")
        op("tools grant pm fake.hold")
        status = {t["tool"]: t["status"] for t in op_json("tools list --agent pm")["tools"]}
        assert status["fake.echo"] == status["fake.hold"] == "granted", status
        assert status["fake.secret"].startswith("not granted."), status
        n = upstream_calls()
        tool("search_tools", {"query": "fake"})
        found = tool_result(n + 2)
        for line in ["fake.echo: granted", "fake.hold: granted",
                     "fake.secret: not granted. Ask the operator to grant it: daffy tools grant pm fake.secret"]:
            assert line in found.splitlines(), (line, found)

    with check("gateway: a codemode script calls the backend through fleetd; its child runs as agent"):
        n = upstream_calls()
        send_tool("codemode", {"script": SCRIPT})
        # The backend holds fake.hold: the script's child waits for it now.
        edge.wait_until_succeeds(f"test -e {MCP}/2.json", timeout=secs(90))
        assert backend_calls() == ["echo", "hold"], backend_calls()
        # The pattern's brackets keep pgrep from matching this command's shell.
        pid = pm.succeed("pgrep -u agent -f '[a]gentd codemode$'").split()
        assert len(pid) == 1, pid
        pm.fail("pgrep -u daffy -f '[a]gentd codemode$'")
        proc = pm.succeed(f"grep -E '^(Uid|Gid|Cap(Inh|Prm|Eff|Amb)|NoNewPrivs):' /proc/{pid[0]}/status")
        for line in proc.splitlines():
            key, *vals = line.split()
            if key in ("Uid:", "Gid:"):
                assert vals == ["901"] * 4, proc
            elif key.startswith("Cap"):
                assert vals == ["0000000000000000"], proc
            else:
                assert vals == ["1"], proc
        edge.succeed(f"touch {MCP}/release")
        edge.wait_until_succeeds(f"test -e {UP}/{n + 2}.json", timeout=secs(90))
        wait_activity("idle", timeout=30)
        lines = tool_result(n + 2).splitlines()
        assert lines == ['echo {"echo":"via-gateway"}', "refused not_granted", 'return: "released"'], lines
        # fake.secret never reached the backend.
        assert backend_calls() == ["echo", "hold"], backend_calls()
        done = pm_events("gateway_call_completed")[-3:]
        assert [e["payload"]["outcome"] for e in done] == ["ok", "not_granted", "ok"], done
        calls = [(c["n"], c["tool"], c["state"], c["outcome"]) for c in op_json("tools calls pm")["calls"]]
        assert calls == [(1, "fake.echo", "done", "ok"), (2, "fake.secret", "done", "not_granted"),
                         (3, "fake.hold", "done", "ok")], calls
  '';
}
