# NixOS VM test of an agent's children (M7; spec/core/children.md;
# agentd/vm.md, "Units", "Tests"; milestones.md M7 done-when 4 and 7).
# Three nodes, as in fleet.nix:
# - `fleet` runs the real fleetd.service: the children's definitions,
#   replicas, model calls and the hold.
# - `pm` runs the agent role with the default daffy.fleetdUrl. Its agentd
#   spawns the subagent `lead` (daffy-child@lead) and subsessions
#   (daffy-sub-<step_id>); lead spawns its own (daffy-sub-lead-<step_id>).
# - `edge` stands in for exe.dev's integration host 169.254.169.254: DNS,
#   nginx for the `fleetd` peer integration (https, X-Exedev-Source-Vm by
#   source address) and the `llm` integration, whose upstream is the
#   scripted model of fake_fleet.py. Each agent, subagent and subsession
#   is scripted the same way: the text of its last item names its next
#   tool call, so an item that pm sends lead can name lead's call, and a
#   subsession's task its own.
{ pkgs, daffy, module }:
let
  edgeIp = "169.254.169.254";
  upstreamPort = 9000;
  # pm's definition with `workdir` as its tools.workdir: v1 has /home/agent,
  # v2 a clone that agent makes (0700, which daffy cannot enter).
  pmText = workdir: ''
    name = "pm"
    identity = "You are the children VM test agent."
    model = "anthropic/claude-haiku-4.5"
    provider.upstream = "amazon-bedrock"
    provider.base_url = "https://fleetd.int.exe.xyz/v1"
    tools.workdir = "${workdir}"
    state.path = "/home/agent/state.md"
    tools.enabled = ["read", "write", "edit", "bash", "send", "spawn_subsession", "spawn_subagent", "end_child", "list_children"]
    limits.daily_cost = "10"
    children.worktree = false
  '';
  definition = pkgs.writeText "pm.toml" (pmText "/home/agent");
  definitionClone = pkgs.writeText "pm-clone.toml" (pmText "/home/agent/repo");
  # The subagent's definition as pm passes it to spawn_subagent: name,
  # operator.address and channels.enabled are set for it.
  lead = ''
    identity = "You are lead, the children VM test's subagent."
    model = "anthropic/claude-haiku-4.5"
    provider.upstream = "amazon-bedrock"
    provider.base_url = "https://fleetd.int.exe.xyz/v1"
    tools.enabled = ["bash", "send", "spawn_subsession", "end_child", "list_children"]
    limits.daily_cost = "1"
  '';
  tls = import ./edge-tls.nix { inherit pkgs; };
  common = {
    fleetVm = "daffy-fleet";
    buildKey = "daffy-builds-1:41alMp1khAJhsR9CWB6bWBklUutIxphgVXoLh4OLmaY=";
    buildsRepo = "example/daffy";
    package = daffy;
  };
in
pkgs.testers.runNixOSTest {
  # A hung test fails in 15 min, not the driver default of 1 h (daffy-644710).
  globalTimeout = 900;
  name = "daffy-children";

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
    };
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
      fleet = {
        upstream = "http://llm.int.exe.xyz/openrouter/v1/messages";
        # Answered 404 by the edge: no VM probes, no pushes in this test.
        exeApiUrl = "http://daffy-exe-api.int.exe.xyz";
        notifyUrl = "http://notify.int.exe.xyz/";
      };
    };
    networking.nameservers = [ edgeIp ];
    security.pki.certificateFiles = [ "${tls}/ca.pem" ];
  };

  nodes.pm = {
    imports = [ module ];
    daffy = common // { role = "agent"; };
    # agentd, lead's agentd and two subsessions' at once.
    virtualisation.memorySize = 2048;
    networking.nameservers = [ edgeIp ];
    security.pki.certificateFiles = [ "${tls}/ca.pem" ];
    environment.systemPackages = [ pkgs.jq ];
  };

  testScript = ''
    import base64, contextlib, json, re, shlex, time
    import datetime as dt

    DATA = "/var/lib/daffy"
    UP = "/var/lib/fake/requests"
    # The `daffy --data` of pm (its default) and of its subagent lead.
    PM = ""
    LEAD = f"--data {DATA}/children/lead"

    def secs(n):
        return dt.timedelta(seconds=n)

    def op(args):
        """daffy as the operator on the fleet VM."""
        return fleet.succeed(f"runuser -u exedev -- daffy {args}")

    def on(who, args):
        """daffy as the operator on the agent VM, against pm or lead."""
        return pm.succeed(f"runuser -u exedev -- daffy {who} {args}")

    def events(who, *kinds):
        return json.loads(on(who, "--json log --kinds " + ",".join(kinds)))["events"]

    def prop(unit, p):
        return pm.succeed(f"systemctl show -p {p} --value {unit}").strip()

    def unit_path(unit):
        """A unit's PATH: its Environment= minus the other variables."""
        env = prop(unit, "Environment")
        m = re.search(r"(?:^|\s)PATH=(\S+)", env)
        assert m, (unit, env)
        return m.group(1)

    def until(what, ok, timeout=60):
        """Waits until `ok()` is true."""
        end = time.monotonic() + timeout
        while not ok():
            assert time.monotonic() < end, f"timed out after {timeout}s: {what}"
            time.sleep(1)

    def marker(name, args):
        """The text that makes the scripted model call `name` (fake_fleet.py)."""
        call = json.dumps({"name": name, "input": args}).encode()
        return "TOOL:" + base64.urlsafe_b64encode(call).decode().rstrip("=")

    def activity(who, a, timeout=60):
        pm.wait_until_succeeds(
            f"runuser -u exedev -- daffy {who} status | grep -x 'activity: {a}'", timeout=secs(timeout))

    def turn(name, args):
        """One operator message to pm that makes it run tool `name`: a model
        step, the tool step and a model step that ends the turn."""
        n = len(events(PM, "step_completed"))
        on(PM, "send " + marker(name, args))
        until(f"pm runs {name}", lambda: len(events(PM, "step_completed")) >= n + 3, timeout=90)
        activity(PM, "idle")

    def tell_lead(name, args):
        """pm sends lead an item that makes lead run tool `name`."""
        turn("send", {"to": "subagent:lead", "text": marker(name, args)})

    def items(who, source):
        return [e["payload"] for e in events(who, "inbox_received") if e["payload"]["source"] == source]

    def paused_by(who):
        """Who paused pm or lead, or None if its last pause was resumed."""
        last = (events(who, "agent_paused", "agent_resumed") or [None])[-1]
        return None if last is None or last["kind"] == "agent_resumed" else last["payload"]["by"]

    def started(who):
        """The subsession_started payloads of pm's or lead's log."""
        return [e["payload"] for e in events(who, "subsession_started")]

    def frozen(unit, state):
        pm.wait_until_succeeds(
            f"systemctl show -p FreezerState --value {unit} | grep -x {state}", timeout=secs(30))

    def upstream_calls():
        return int(edge.succeed(f"ls {UP} | wc -l").strip())

    def loop(name):
        """A bash step that counts in /home/agent/<name>.count until <name>.stop exists."""
        cmd = (f"i=0; while [ ! -e /home/agent/{name}.stop ]; do i=$((i+1));"
               f" echo $i > /home/agent/{name}.count; sleep 0.5; done; echo {name}-done")
        return marker("bash", {"command": cmd, "timeout": 600})

    def counting(name):
        a = pm.succeed(f"cat /home/agent/{name}.count").strip()
        pm.wait_until_succeeds(f"[ \"$(cat /home/agent/{name}.count)\" != '{a}' ]", timeout=secs(10))

    def still(name):
        a = pm.succeed(f"cat /home/agent/{name}.count")
        time.sleep(3)
        assert pm.succeed(f"cat /home/agent/{name}.count") == a, name

    def refusal(path):
        """fleetd's answer to a model call that names `path` in x-daffy-agent:
        status, x-daffy-refused and the refusal code."""
        out = pm.succeed(
            "curl -sS -D /tmp/h -o /tmp/b -w '%{http_code}' -X POST -H 'x-daffy-step: 1'"
            f" -H {shlex.quote('x-daffy-agent: ' + path)}"
            " --data-binary '{}' https://fleetd.int.exe.xyz/v1/messages;"
            " echo; grep -ic '^x-daffy-refused: 1' /tmp/h || true; cat /tmp/b")
        status, refused, body = out.split("\n", 2)
        code = json.loads(body).get("error", {}).get("code") if status == "403" else body
        return int(status), int(refused), code

    def dump():
        """What a failed subtest leaves to read: each node's daffy units."""
        for m, units in [
            (pm, ["agentd", "'daffy-*'", "polkit"]),
            (fleet, ["fleetd"]),
            (edge, ["nginx", "fake-model"]),
        ]:
            for cmd in [
                "journalctl --no-pager -n 300 " + " ".join(f"-u {u}" for u in units),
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
    for m in (edge, fleet, pm):
        m.wait_for_unit("network.target")
        m.wait_until_succeeds("ip -o link show dev eth1 up | grep -q eth1")
    edge.succeed("ip addr replace ${edgeIp}/32 dev eth1")
    for m in (fleet, pm):
        m.succeed("ip route replace ${edgeIp}/32 dev eth1")
    edge.wait_for_unit("dnsmasq.service")
    edge.wait_for_unit("nginx.service")
    edge.wait_for_open_port(${toString upstreamPort})

    with check("pm provisions from fleetd; the module makes sub/ and children/"):
        fleet.wait_for_unit("fleetd.service")
        fleet.wait_for_open_port(8000)
        assert op("def add pm ${definition}").startswith("v1 ")
        pm.wait_for_unit("multi-user.target")
        pm.succeed("daffy-provision")
        pm.wait_for_unit("agentd.service")
        pm.wait_until_succeeds("runuser -u exedev -- daffy status | grep -q pm", timeout=secs(30))
        pm.succeed(f"stat -c '%U:%G %a' {DATA}/sub | grep -x 'daffy:daffy-op 700'")
        pm.succeed(f"stat -c '%U:%G %a' {DATA}/children | grep -x 'daffy:daffy-op 710'")

    with check("uid daffy may start the children's helpers and units; no transient unit of their names"):
        def as_daffy(cmd):
            return pm.execute(f"runuser -u daffy -- {cmd} 2>&1")
        sdrun = "systemd-run --no-ask-password --quiet"
        for n, how in [(9001, "--uid=0"), (9002, "--uid=1000"), (9003, "--uid=daffy"), (9004, "")]:
            rc, out = as_daffy(f"{sdrun} --unit=daffy-sub-{n} {how} sh -c 'id -u > /tmp/sub-{n}'")
            assert rc != 0, (n, out)
            rc, out = as_daffy(f"{sdrun} --unit=daffy-sub-lead-{n} {how} sh -c 'id -u > /tmp/sub-{n}'")
            assert rc != 0, (n, out)
        for unit in ["daffy-sub-start@9005.service", "daffy-sub-thaw@9005.service", "daffy-child@probe.service"]:
            rc, out = as_daffy(f"{sdrun} --unit={unit} --uid=0 sh -c 'id -u > /tmp/sub-9005'")
            assert rc != 0 and "fragment" in out, (unit, out)
        time.sleep(1)
        pm.fail("ls /tmp/sub-900*")
        # polkit lets daffy start them: daffy-child@ finds no definition (its
        # condition), daffy-sub-start@ no job file (the helper fails).
        rc, out = as_daffy("systemctl --no-ask-password start daffy-child@probe.service")
        assert rc == 0, out
        assert prop("daffy-child@probe", "ConditionResult") == "no"
        rc, out = as_daffy("systemctl --no-ask-password start daffy-sub-start@9006.service")
        assert rc != 0 and "Interactive authentication required" not in out, out
        pm.succeed("systemctl is-failed --quiet daffy-sub-start@9006.service")
        rc, out = as_daffy("systemctl --no-ask-password stop agentd")
        assert rc != 0 and prop("agentd", "ActiveState") == "active", out

    with check("spawn_subagent: daffy-child@lead runs its agentd as daffy, its tools as agent (done-when 4)"):
        turn("spawn_subagent", {"name": "lead", "definition": """${lead}""",
                                "state": "# lead\nYou lead the VM test.\n", "worktree": False,
                                "prompt": "Wait for pm's tasks."})
        pm.wait_for_unit("daffy-child@lead.service")
        assert [e["payload"]["name"] for e in events(PM, "subagent_started")] == ["lead"]
        assert prop("daffy-child@lead", "User") == "daffy"
        assert prop("daffy-child@lead", "Restart") == "always"
        # agentd/vm.md, "Units": a child has every setting of agentd.service
        # but its ExecStart (nix/agentd-unit.nix), its PATH too, and no entry
        # of that PATH twice (daffy-c1ec).
        for p in ["User", "Group", "SupplementaryGroups", "CapabilityBoundingSet",
                  "Restart", "RestartUSec", "RestartPreventExitStatus", "KillMode",
                  "TimeoutStopUSec", "UMask"]:
            val = prop("daffy-child@lead", p)
            assert val and val == prop("agentd", p), (p, val)
        assert prop("daffy-child@lead", "Group") == "daffy-op"
        assert prop("daffy-child@lead", "UMask") == "0077"
        assert prop("daffy-child@lead", "KillMode") == "mixed"
        assert set(prop("daffy-child@lead", "SupplementaryGroups").split()) == {"daffy", "agent"}
        paths = {unit: unit_path(unit) for unit in ["agentd", "daffy-child@lead"]}
        for unit, path in paths.items():
            entries = path.split(":")
            assert len(entries) == len(set(entries)), (unit, path)
        assert paths["daffy-child@lead"] == paths["agentd"], paths
        pid = prop("daffy-child@lead", "MainPID")
        cmdline = pm.succeed(f"tr '\\0' ' ' < /proc/{pid}/cmdline")
        assert f"--data {DATA}/children/lead --parent pm --tool-user agent" in cmdline, cmdline
        assert pm.succeed(f"grep ^Uid: /proc/{pid}/status").split()[1:] == ["900"] * 4
        pm.succeed(f"stat -c '%U:%G %a' {DATA}/children/lead | grep -x 'daffy:daffy-op 710'")
        pm.wait_until_succeeds(f"stat -c '%U:%G %a' {DATA}/children/lead/agentd.sock | grep -x 'daffy:daffy-op 660'")
        pm.wait_until_succeeds(f"runuser -u exedev -- daffy {LEAD} status | grep -qx 'agent: pm/lead'", timeout=secs(30))
        pm.succeed("stat -c %U /home/agent/state-lead.md | grep -x agent")
        assert "You lead the VM test." in pm.succeed("cat /home/agent/state-lead.md")
        # Its definition and its log reach fleetd under pm.
        fleet.wait_until_succeeds("test -s /var/lib/fleetd/replicas/pm/lead.db", timeout=secs(60))
        tell_lead("bash", {"command": "id -u > /home/agent/lead.uid; pwd >> /home/agent/lead.uid"})
        pm.wait_until_succeeds("test -s /home/agent/lead.uid", timeout=secs(60))
        assert pm.succeed("cat /home/agent/lead.uid").split() == ["901", "/home/agent"]
        pm.succeed("stat -c %U /home/agent/lead.uid | grep -x agent")

    with check("the subagent's send to parent reaches pm's inbox as subagent:lead (done-when 4)"):
        tell_lead("send", {"to": "parent", "text": "lead reports: ready"})
        until("pm gets lead's report", lambda: any("lead reports: ready" in i["body"] for i in items(PM, "subagent:lead")))

    with check("lead's subsession runs in daffy-sub-lead-<id> and reports to lead, not pm (done-when 4)"):
        task = marker("bash", {"command": "id -u > /home/agent/lead-sub.txt"})
        tell_lead("spawn_subsession", {"task": task, "context": "fresh", "worktree": False})
        until("lead starts a subsession", lambda: len(started(LEAD)) == 1)
        sub = started(LEAD)[0]
        assert sub["unit"] == f"daffy-sub-lead-{sub['step_id']}", sub
        until("lead gets its subsession's item", lambda: items(LEAD, f"subsession:{sub['step_id']}"))
        item = items(LEAD, f"subsession:{sub['step_id']}")
        assert len(item) == 1 and item[0]["meta"]["status"] == "done", item
        assert pm.succeed("cat /home/agent/lead-sub.txt").strip() == "901"
        assert started(PM) == [] and not [e for e in events(PM, "inbox_received") if e["payload"]["source"].startswith("subsession:")]
        fleet.wait_until_succeeds(f"test -s /var/lib/fleetd/replicas/pm/lead/sub-{sub['step_id']}.db", timeout=secs(60))
        # Once fleetd has its whole log, lead removes its data directory.
        pm.wait_until_fails(f"test -e {DATA}/children/lead/sub/{sub['step_id']}", timeout=secs(180))

    with check("two long subsessions: pm's daffy-sub-<id> and lead's daffy-sub-lead-<id>"):
        turn("spawn_subsession", {"task": loop("a"), "context": "fresh", "worktree": False})
        tell_lead("spawn_subsession", {"task": loop("b"), "context": "fresh", "worktree": False})
        until("pm and lead each start one", lambda: len(started(PM)) == 1 and len(started(LEAD)) == 2)
        a, b = started(PM)[0], started(LEAD)[1]
        unit_a, unit_b = a["unit"], b["unit"]
        assert unit_a == f"daffy-sub-{a['step_id']}" and unit_b == f"daffy-sub-lead-{b['step_id']}", (a, b)
        pm.wait_until_succeeds("test -s /home/agent/a.count && test -s /home/agent/b.count", timeout=secs(60))
        for unit in [unit_a, unit_b]:
            assert prop(unit, "User") == "daffy" and prop(unit, "Restart") == "no", unit
        pm.succeed(f"stat -c '%U:%G %a' {DATA}/sub/{a['step_id']} | grep -x 'daffy:daffy-op 700'")
        pm.succeed('[ "$(stat -c %U /home/agent/a.count /home/agent/b.count | sort -u)" = agent ]')

    with check("a pause of pm freezes its subsessions and pauses lead, which freezes its own; resume undoes it (done-when 7)"):
        calls = upstream_calls()
        on(PM, "pause 'vm test'")
        frozen(unit_a, "frozen")
        activity(LEAD, "paused", timeout=30)
        assert paused_by(LEAD) == "parent", events(LEAD, "agent_paused")
        frozen(unit_b, "frozen")
        still("a")
        still("b")
        assert upstream_calls() == calls, (calls, upstream_calls())
        on(PM, "resume")
        frozen(unit_a, "running")
        activity(LEAD, "idle", timeout=30)
        assert paused_by(LEAD) is None
        frozen(unit_b, "running")
        counting("a")
        counting("b")

    with check("a restart of pm's agentd leaves its subsession running (A20)"):
        pid = prop("agentd", "MainPID")
        pm.succeed("systemctl restart agentd")
        pm.wait_until_succeeds(f"[ \"$(systemctl show -p MainPID --value agentd)\" != {pid} ] && systemctl is-active agentd")
        activity(PM, "idle")
        assert prop(unit_a, "ActiveState") == "active"
        counting("a")

    with check("a hold of pm: the cascade, and fleetd refuses every child's model call; release undoes it (done-when 7)"):
        op("fleet hold pm --reason 'vm test'")
        activity(PM, "paused")
        assert paused_by(PM) == "fleetd", events(PM, "agent_paused")
        frozen(unit_a, "frozen")
        activity(LEAD, "paused", timeout=30)
        frozen(unit_b, "frozen")
        for path in ["pm", "pm/lead", f"pm/sub-{a['step_id']}", f"pm/lead/sub-{b['step_id']}"]:
            assert refusal(path) == (403, 1, "agent_stopped"), (path, refusal(path))
        op("fleet release pm")
        activity(PM, "idle")
        frozen(unit_a, "running")
        activity(LEAD, "idle", timeout=30)
        frozen(unit_b, "running")
        counting("a")
        counting("b")

    with check("each subsession's item reaches its parent once"):
        pm.succeed("touch /home/agent/a.stop /home/agent/b.stop")
        until("pm gets a's item", lambda: items(PM, f"subsession:{a['step_id']}"), timeout=90)
        until("lead gets b's item", lambda: items(LEAD, f"subsession:{b['step_id']}"), timeout=90)
        for who, s in [(PM, a), (LEAD, b)]:
            item = items(who, f"subsession:{s['step_id']}")
            assert len(item) == 1 and item[0]["meta"]["status"] == "done", (who, item)
        pm.wait_until_fails(f"systemctl is-active {unit_a} {unit_b}", timeout=secs(30))

    with check("end_child stops daffy-child@lead"):
        turn("end_child", {"child": "lead", "reason": "vm test"})
        pm.wait_until_fails("systemctl is-active daffy-child@lead.service", timeout=secs(30))
        assert [e["payload"]["name"] for e in events(PM, "subagent_ended")] == ["lead"]

    with check("tools.workdir a 0700 clone of agent's: bash, a background job and a worktree subsession run in it"):
        # agent makes it with its own bash, as on a VM: 0700 under agentd's UMask.
        turn("bash", {"command": "git init -q -b main /home/agent/repo && git -C /home/agent/repo"
                                 " -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m init"})
        pm.succeed("stat -c '%U:%G %a' /home/agent/repo | grep -x 'agent:agent 700'")
        pm.fail("runuser -u daffy -- ls /home/agent/repo")
        assert op("def push pm ${definitionClone} -m 'the clone'").startswith("v2 ")
        fleet.wait_until_succeeds(
            "runuser -u exedev -- daffy def log pm | grep -E '^v2 .*\\(running\\)$'", timeout=secs(90))
        turn("bash", {"command": "pwd > /home/agent/clone.pwd; id -u >> /home/agent/clone.pwd"})
        assert pm.succeed("cat /home/agent/clone.pwd").split() == ["/home/agent/repo", "901"]
        turn("bash", {"command": "pwd > /home/agent/clone-bg.pwd", "background": True})
        pm.wait_until_succeeds("test -s /home/agent/clone-bg.pwd", timeout=secs(60))
        assert pm.succeed("cat /home/agent/clone-bg.pwd").strip() == "/home/agent/repo"
        until("pm gets the job's item", lambda: [e for e in events(PM, "inbox_received")
                                                 if e["payload"]["source"].startswith("tool:")])
        activity(PM, "idle")
        task = marker("bash", {"command": "pwd > /home/agent/clone-sub.pwd; id -u >> /home/agent/clone-sub.pwd"})
        turn("spawn_subsession", {"task": task, "context": "fresh", "worktree": True})
        until("pm starts a subsession with a worktree", lambda: len(started(PM)) == 2)
        sub = started(PM)[1]
        until("pm gets its item", lambda: items(PM, f"subsession:{sub['step_id']}"), timeout=90)
        item = items(PM, f"subsession:{sub['step_id']}")
        assert len(item) == 1 and item[0]["meta"]["status"] == "done", item
        tree = f"/home/agent/repo/.daffy/worktrees/sub-{sub['step_id']}"
        assert pm.succeed("cat /home/agent/clone-sub.pwd").split() == [tree, "901"]
        pm.succeed("stat -c '%U:%G %a' /home/agent/repo/.daffy/worktrees | grep -x 'agent:agent 700'")
        # The repo has no .gitignore: .daffy/ ignores itself.
        status = pm.succeed("runuser -u agent -- env HOME=/home/agent git -C /home/agent/repo status --porcelain")
        assert status == "", status
  '';
}
