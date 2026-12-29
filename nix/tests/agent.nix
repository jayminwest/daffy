# NixOS VM test of the agent role (spec/agentd/vm.md, "Tests"; P8). Two
# nodes: `agent` runs the daffy module with role agent; `edge` stands in for
# exe.dev's integration host 169.254.169.254 (DNS on 53, HTTP on 80). A fake
# fleetd on the agent node serves the agent API of `agentd --fleetd`
# (definition sync, commands, replication, restore) and a scripted model
# (fake_fleet.py), so every tool runs through agentd, as on a real VM.
{ pkgs, daffy, module }:
let
  edgeIp = "169.254.169.254";
  definition = pkgs.writeText "definition.toml" ''
    name = "agent-test"
    identity = "You are the VM test agent."
    model = "anthropic/claude-haiku-4.5"
    provider.upstream = "amazon-bedrock"
    provider.base_url = "http://127.0.0.1:8000"
    tools.workdir = "/home/agent"
    state.path = "/home/agent/state.md"
    tools.enabled = ["read", "write", "edit", "bash"]
    definition.check_every = "2s"
  '';
in
pkgs.testers.runNixOSTest {
  # A hung test fails in 15 min, not the driver default of 1 h (daffy-644710).
  globalTimeout = 900;
  name = "daffy-agent";

  nodes.edge = {
    networking.firewall.enable = false;
    services.dnsmasq = {
      enable = true;
      resolveLocalQueries = false;
      settings = {
        no-resolv = true;
        address = [ "/example.com/192.0.2.1" "/int.exe.xyz/${edgeIp}" ];
      };
    };
    systemd.services.fake-integration = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 -m http.server --bind 0.0.0.0 80 --directory /etc";
    };
  };

  nodes.agent = { pkgs, ... }: {
    imports = [ module ];
    daffy = {
      role = "agent";
      fleetVm = "daffy-fleet";
      buildKey = "daffy-builds-1:41alMp1khAJhsR9CWB6bWBklUutIxphgVXoLh4OLmaY=";
      buildsRepo = "example/daffy";
      fleetdUrl = "http://127.0.0.1:8000";
      package = daffy;
    };
    virtualisation.memorySize = 2048;
    # The deploy test packs the next generation's closure twice, then unpacks it.
    virtualisation.diskSize = 8192;
    networking.nameservers = [ edgeIp ];
    environment.systemPackages = [ pkgs.dig pkgs.zstd pkgs.jq ];

    # Test only: the fake model checks no key, but agentd needs one to call it.
    systemd.services.agentd.environment.OPENROUTER_API_KEY = "test-key-not-a-secret";
    # glibc drops TMPDIR for daffy-tool-exec's wrapper (secure-exec); a tool must still get it.
    systemd.services.agentd.environment.TMPDIR = "/var/tmp";
    systemd.services.agentd.path = [ pkgs.dig ];
    systemd.services.fake-fleet = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_fleet.py} 8000 ${definition} /var/lib/fake/requests /var/lib/daffy/agent.db";
    };
    # Generation 2 for the deploy test: agentd.service changes, so it restarts.
    specialisation.next.configuration.systemd.services.agentd.environment.DAFFY_TEST_GENERATION = "2";
  };

  testScript = ''
    import base64, json, re, shlex, time
    import contextlib
    import datetime as dt

    DATA = "/var/lib/daffy"
    OUT = "/var/lib/daffy-bg"
    REQ = "/var/lib/fake/requests"
    PY = "${pkgs.python3}/bin/python3"
    EXEC = "/run/wrappers/bin/daffy-tool-exec"

    def secs(n):
        return dt.timedelta(seconds=n)

    def daffy(args):
        """The CLI as the operator, with its default data directory (a VM's)."""
        return agent.succeed(f"runuser -u exedev -- daffy {args}")

    def requests():
        return int(agent.succeed(f"ls {REQ} | wc -l").strip())

    def request(n):
        agent.wait_until_succeeds(f"test -e {REQ}/{n}.json", timeout=secs(60))
        return json.loads(agent.succeed(f"cat {REQ}/{n}.json"))

    def tool(name, args):
        """One tool step; returns the request that carries its result."""
        n = requests()
        call = json.dumps({"name": name, "input": args}).encode()
        daffy("send TOOL:" + base64.urlsafe_b64encode(call).decode().rstrip("="))
        request(n + 1)
        return json.dumps(request(n + 2)["messages"][-1])

    def fake(path, body=None):
        """The fake fleetd's test routes: GET, or POST of `body`."""
        post = "" if body is None else f"--data-binary {shlex.quote(body)} "
        return json.loads(agent.succeed(f"curl -sS --fail-with-body {post}http://127.0.0.1:8000{path}"))

    def last_seq():
        return int(daffy("log").strip().splitlines()[-1].split()[1])

    def replicated():
        """Waits until fleetd has every event of the log; returns its state.
        The only rejections allowed are `stale_epoch` to an old disk's
        pushes after a restore (agentd/replication.md)."""
        seq = last_seq()
        agent.wait_until_succeeds(
            "curl -sS http://127.0.0.1:8000/fake/state"
            f" | jq -e '.epoch as $e | .replicated_seq >= {seq}"
            " and all(.rejected[]; .code == \"stale_epoch\" and .epoch < $e)'", timeout=secs(60))
        return fake("/fake/state")

    def prop(unit, p):
        return agent.succeed(f"systemctl show -p {p} --value {unit}").strip()

    def caps_zero(text):
        caps = [l for l in text.splitlines() if l.startswith("Cap")]
        assert caps and all(l.split()[1] == "0000000000000000" for l in caps), text

    def no_new_privs(text):
        """A tool process: no setuid program or file capability it runs gains a privilege."""
        assert re.search(r"^NoNewPrivs:\s+1$", text, re.M), text

    def dump():
        """What a failed subtest leaves to read: agentd's and the jobs' units."""
        for cmd in [
            "journalctl -u agentd -u 'daffy-bg-*' --no-pager -n 200",
            # agentd's own lines (its stderr), without systemd's.
            "journalctl -u agentd -o cat --no-pager -n 100",
            "systemctl status --no-pager --full agentd 'daffy-bg-*'",
            "systemctl show -p ActiveState,SubState,FreezerState,User 'daffy-bg-[0-9]*'",
            "journalctl -u polkit --no-pager -n 50",
        ]:
            _, out = agent.execute(f"{cmd} 2>&1")
            print(f"--- {cmd}\n{out}")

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
    for m in (edge, agent):
        m.wait_for_unit("network.target")
        m.wait_until_succeeds("ip -o link show dev eth1 up | grep -q eth1")
    edge.succeed("ip addr replace ${edgeIp}/32 dev eth1")
    agent.succeed("ip route replace ${edgeIp}/32 dev eth1")
    edge.wait_for_unit("dnsmasq.service")
    edge.wait_for_open_port(80)
    agent.wait_for_unit("multi-user.target")
    agent.wait_for_open_port(8000)

    with check("an unprovisioned VM does not start agentd"):
        assert prop("agentd", "ActiveState") == "inactive"

    with check("daffy-provision makes the agent and starts it"):
        agent.succeed("daffy-provision")
        agent.wait_for_unit("agentd.service")
        agent.wait_until_succeeds(f"stat {DATA}/agentd.sock")
        agent.succeed(f"stat -c '%U:%G %a' {DATA} | grep -x 'daffy:daffy-op 710'")
        agent.succeed(f"stat -c '%U:%G %a' {DATA}/agentd.sock | grep -x 'daffy:daffy-op 660'")
        agent.succeed(f"stat -c '%U:%G %a' {DATA}/definition.toml | grep -x 'daffy:daffy-op 640'")
        agent.succeed("stat -c '%U:%G %a' /home/agent | grep -x 'agent:agent 750'")

    with check("uid exedev runs daffy status; uid daffy gets the link ops only; no other uid gets not_operator"):
        out = daffy("status")
        assert "agent-test" in out, out
        version = agent.succeed("agentd --version").strip()
        assert re.fullmatch(r"agentd \S+ \([0-9a-f]{12}(-dirty)?\)", version), version
        assert version in daffy("--json status"), version
        # uid daffy is agentd's own: the other agentd of a parent link, which
        # may use the link ops only (core/children.md, "Parent link").
        rc, out = agent.execute(f"runuser -u daffy -- daffy --data {DATA} status 2>&1")
        assert rc == 1 and "agentd's own uid has the link ops only" in out, (rc, out)
        # A uid that can reach the socket (group daffy-op) but is neither the
        # operator's nor agentd's gets one not_operator line before the close
        # (exit 1), not agentd_down (exit 8). Absolute path: systemd's PATH.
        nobody = (
            "systemd-run --quiet --wait --pipe --collect --uid=nobody --gid=daffy-op --"
            " /run/current-system/sw/bin/daffy"
        )
        rc, out = agent.execute(f"{nobody} --data {DATA} status 2>&1")
        assert rc == 1, (rc, out)
        assert "is not the operator; agentd answers only " in out, (rc, out)
        assert "without sudo" in out and "agentd is not running" not in out, (rc, out)
        rc, out = agent.execute(f"{nobody} --json --data {DATA} status 2>&1")
        assert rc == 1 and json.loads(out)["code"] == "not_operator", (rc, out)

    with check("agentd has no capability; uid daffy cannot become root"):
        status = agent.succeed(f"cat /proc/{prop('agentd', 'MainPID')}/status")
        caps = {l.split(":")[0]: int(l.split()[1], 16) for l in status.splitlines() if l.startswith("Cap")}
        for k in ["CapInh", "CapPrm", "CapEff", "CapAmb"]:
            assert caps[k] == 0, (k, status)
        # The bounding set keeps CAP_SETGID, CAP_SETUID, CAP_SETPCAP (6-8) only
        # so that daffy-tool-exec's wrapper gets them.
        assert caps["CapBnd"] == 0x1c0, status
        groups = agent.succeed(f"grep ^Groups: /proc/{prop('agentd', 'MainPID')}/status").split()[1:]
        op = agent.succeed("getent group daffy-op | cut -d: -f3").strip()
        assert sorted(groups) == sorted(["900", "901", op]), groups
        # A process with agentd's credentials, as its unit sets them.
        like_agentd = (
            "systemd-run --quiet --wait --pipe --collect --uid=daffy --gid=daffy-op"
            " -p 'SupplementaryGroups=daffy agent'"
            " -p 'CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP' --"
        )
        for call in ["os.setuid(0)", "os.setresuid(0, 0, 0)", "os.setgid(0)", "os.setuid(1000)"]:
            rc, out = agent.execute(f"{like_agentd} {PY} -c 'import os; {call}' 2>&1")
            assert rc != 0 and "PermissionError" in out, (call, rc, out)
        # The helper drops it to agent, with no capability, and to nothing else.
        # Absolute paths: a transient unit's PATH is systemd's default.
        assert agent.succeed(f"{like_agentd} {EXEC} ${pkgs.coreutils}/bin/id -u").strip() == "901"
        dropped = agent.succeed(f"{like_agentd} {EXEC} ${pkgs.gnugrep}/bin/grep -E '^(Cap(Inh|Prm|Eff|Amb)|NoNewPrivs):' /proc/self/status")
        caps_zero(dropped)
        no_new_privs(dropped)
        rc, out = agent.execute(f"{like_agentd} {EXEC} {PY} -c 'import os; os.setuid(0)' 2>&1")
        assert rc != 0 and "PermissionError" in out, (rc, out)
        agent.succeed(f"stat -c '%U:%G %a' {EXEC} | grep -x 'root:daffy 510'")
        agent.succeed("stat -c '%U %a' /etc/daffy/tool-user | grep -x 'root 444'")
        rc, out = agent.execute(f"runuser -u agent -- {EXEC} id -u 2>&1")
        assert rc != 0 and "901" not in out, (rc, out)

    with check("daffy-provision on a VM with an agent.db exits 4"):
        before = agent.succeed(f"ls -i {DATA}/agent.db")
        rc, _ = agent.execute("daffy-provision")
        assert rc == 4, rc
        assert agent.succeed(f"ls -i {DATA}/agent.db") == before

    with check("the nftables rule: only root and daffy reach the integration host; DNS is open"):
        agent.succeed("curl -sS --max-time 5 http://${edgeIp}/hostname")
        agent.succeed("runuser -u daffy -- curl -sS --max-time 5 http://${edgeIp}/hostname")
        rc, _ = agent.execute("runuser -u agent -- curl -sS --max-time 5 http://${edgeIp}/hostname")
        assert rc == 7, rc
        rc, _ = agent.execute("runuser -u agent -- curl -sS -g --max-time 5 'http://[::ffff:${edgeIp}]/hostname'")
        assert rc == 7, rc
        agent.succeed("nft list chain inet daffy output | grep -F 'fe80::/10'")
        agent.succeed("runuser -u agent -- dig +short +time=3 @${edgeIp} example.com | grep -x 192.0.2.1")

    with check("a bash step runs as agent with no capabilities, keeps agentd's environment and cannot reach <data>"):
        tool("bash", {"command": r"""
          { id -u; grep -E '^(Cap(Inh|Prm|Eff|Amb)|NoNewPrivs):' /proc/self/status
            cat /var/lib/daffy/definition.toml >/dev/null 2>&1 && echo LEAK-read-definition
            ls /var/lib/daffy >/dev/null 2>&1 && echo LEAK-list-data
            echo x >> /var/lib/daffy/definition.toml 2>/dev/null && echo LEAK-write-definition
            echo x >> /var/lib/daffy/agent.db 2>/dev/null && echo LEAK-write-db
            touch /nix/store/daffy-test 2>/dev/null && echo LEAK-write-store
            curl -s --max-time 5 --unix-socket /var/lib/daffy/agentd.sock http://agentd/ >/dev/null 2>&1 && echo LEAK-socket
            curl -s --max-time 5 http://${edgeIp}/ >/dev/null 2>&1 && echo LEAK-integration
            curl -s --max-time 5 http://fleetd.int.exe.xyz/ >/dev/null 2>&1 && echo LEAK-integration-name
            getent hosts example.com
            ln -sf /var/lib/daffy/agent.db /home/agent/db-link
            echo "TMPDIR=$TMPDIR"
            printenv DAFFY_TOOL_ENV >/dev/null && echo LEAK-tool-env
          } > /home/agent/fg.txt 2>&1"""})
        out = agent.succeed("cat /home/agent/fg.txt")
        assert out.splitlines()[0] == "901", out
        caps_zero(out)
        no_new_privs(out)
        assert "LEAK-" not in out, out
        assert "192.0.2.1" in out, out
        assert "TMPDIR=/var/tmp" in out.splitlines(), out
        assert "command not found" not in out, out
        agent.succeed("stat -c %U /home/agent/fg.txt | grep -x agent")

    with check("agentd kills a bash step's leftover process as agent, and reads state.md as agent"):
        # agentd has no CAP_KILL: the kill of the step's group is a tool-io request.
        tool("bash", {"command": "sleep 600 & echo $! > /home/agent/orphan.pid"})
        pid = agent.succeed("cat /home/agent/orphan.pid").strip()
        agent.wait_until_fails(f"kill -0 {pid}", timeout=secs(10))
        # A symlink the agent plants in state.md: the tracker reads it as
        # agent, so the target's text never reaches the log.
        secret = "You are the VM test agent"
        agent.succeed(f"grep -q {shlex.quote(secret)} {DATA}/definition.toml")
        tool("bash", {"command": "cp state.md state.bak && ln -sf /var/lib/daffy/definition.toml state.md"})
        tool("bash", {"command": "rm state.md && mv state.bak state.md"})
        leaked = agent.succeed(
            f"{PY} -c 'import sqlite3, sys; db = sqlite3.connect(\"file:{DATA}/agent.db?mode=ro\", uri=True);"
            " print(db.execute(\"SELECT count(*) FROM events WHERE kind = ? AND instr(payload, ?) > 0\","
            f" (\"state_changed\", sys.argv[1])).fetchone()[0])' {shlex.quote(secret)}").strip()
        assert leaked == "0", leaked

    with check("a read in the agent's git repo has the git part: git runs as agent"):
        tool("bash", {"command": "mkdir repo && cd repo && echo one > notes.md && git init -q"
                      " && git add notes.md && git -c user.name=t -c user.email=t@example.com commit -qm first"
                      " && git rev-parse HEAD > ../head.txt && git status --short 2> ../git.err"})
        head = agent.succeed("cat /home/agent/head.txt").strip()
        agent.succeed("stat -c %U /home/agent/repo/.git | grep -x agent")
        # XDG_CONFIG_HOME is the tool user's: no "unable to access
        # '/var/lib/daffy/.config/git/ignore'" from daffy's HOME.
        assert agent.succeed("cat /home/agent/git.err") == "", agent.succeed("cat /home/agent/git.err")
        result = tool("read", {"path": "/home/agent/repo/notes.md"})
        assert f"git {head[:7]}" in result and "(dirty)" not in result, result
        tool("bash", {"command": "echo two >> repo/notes.md"})
        result = tool("read", {"path": "/home/agent/repo/notes.md"})
        assert f"git {head[:7]} (dirty)" in result, result

    with check("a write step to definition.toml fails with permission denied"):
        before = agent.succeed(f"sha256sum {DATA}/definition.toml")
        result = tool("write", {"path": f"{DATA}/definition.toml", "content": "name = \"x\"\n"})
        assert "permission denied" in result.lower() and "definition.toml" in result, result
        assert agent.succeed(f"sha256sum {DATA}/definition.toml") == before

    with check("a write step through a symlink to agent.db fails"):
        result = tool("write", {"path": "/home/agent/db-link", "content": "x"})
        assert "permission denied" in result.lower(), result

    with check("a background job runs as agent in its own unit; pause freezes it"):
        tool("bash", {"background": True, "command": r"""
          id -u > /home/agent/bg.uid; echo "TMPDIR=$TMPDIR" > /home/agent/bg.env
          grep -E '^(Cap(Inh|Prm|Eff|Amb)|NoNewPrivs):' /proc/self/status > /home/agent/bg.caps
          i=0; while [ ! -e /home/agent/bg.stop ]; do i=$((i+1)); echo $i > /home/agent/bg.count; sleep 0.5; done
          echo "BG-$((40+2))-DONE" """})
        agent.wait_for_file("/home/agent/bg.caps")
        assert agent.succeed("cat /home/agent/bg.uid").strip() == "901"
        # The environment of a foreground bash step, not only its PATH.
        assert agent.succeed("cat /home/agent/bg.env").strip() == "TMPDIR=/var/tmp"
        caps_zero(agent.succeed("cat /home/agent/bg.caps"))
        no_new_privs(agent.succeed("cat /home/agent/bg.caps"))
        unit = agent.succeed("systemctl list-units --plain --no-legend 'daffy-bg-[0-9]*' | cut -d' ' -f1").strip()
        assert unit.startswith("daffy-bg-"), unit
        assert prop(unit, "User") in ("agent", "901"), prop(unit, "User")
        agent.succeed(f"stat -c '%U %a' {DATA}/bg | grep -x 'daffy 700'")
        # A probe, not a check: agentd's own call, made by hand as daffy.
        # Its result goes to the log; then root thaws, and agentd must freeze.
        rc, out = agent.execute(
            "runuser -u daffy -- busctl --allow-interactive-authorization=no call"
            " org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager"
            f" FreezeUnit s {unit} 2>&1")
        print(f"--- probe: FreezeUnit {unit} as daffy: exit {rc}: {out.strip()}; FreezerState {prop(unit, 'FreezerState')}")
        agent.execute(f"systemctl thaw {unit}")
        agent.wait_until_succeeds(f"systemctl show -p FreezerState --value {unit} | grep -x running", timeout=secs(30))
        daffy("pause test")
        # On CI the freeze lands in ~1 s. A 30 s timeout here was a bug every
        # time, never nested-virt slowness: agentd never froze the unit
        # (daffy-c5a0, daffy-11ed). Do not raise the wait; read the dump.
        agent.wait_until_succeeds(f"systemctl show -p FreezerState --value {unit} | grep -x frozen", timeout=secs(30))
        a = agent.succeed("cat /home/agent/bg.count")
        time.sleep(3)
        assert agent.succeed("cat /home/agent/bg.count") == a
        daffy("resume")
        agent.wait_until_succeeds(f"systemctl show -p FreezerState --value {unit} | grep -x running", timeout=secs(30))
        agent.wait_until_succeeds(f"[ \"$(cat /home/agent/bg.count)\" != '{a.strip()}' ]", timeout=secs(10))

    with check("daffy cannot start a background unit as root or as another user"):
        def as_daffy(cmd):
            return agent.execute(f"runuser -u daffy -- {cmd} 2>&1")
        sdrun = "systemd-run --no-ask-password --quiet"
        for n, how in [(9001, "--uid=0"), (9002, "--uid=1000"), (9003, "")]:
            rc, out = as_daffy(f"{sdrun} --unit=daffy-bg-{n} {how} sh -c 'id -u > /tmp/bg-{n}'")
            assert rc != 0, (n, out)
        # The templates are fragments: no transient unit can take their names.
        for helper in ["start", "thaw", "clean"]:
            rc, out = as_daffy(f"{sdrun} --unit=daffy-bg-{helper}@9004.service --uid=0 sh -c 'id -u > /tmp/bg-9004'")
            assert rc != 0 and "fragment" in out, (helper, out)
        # A job file cannot choose the user: the helper refuses it.
        job = '{"uid": 0, "command": "id -u > /tmp/bg-9005"}'
        agent.succeed(f"install -d -o daffy -g daffy-op -m 700 {DATA}/bg/9005 && echo '{job}' > {DATA}/bg/9005/job")
        rc, out = as_daffy("systemctl --no-ask-password start daffy-bg-start@9005.service")
        assert rc != 0, out
        agent.wait_until_succeeds("journalctl -u daffy-bg-start@9005.service | grep -q 'unknown field'", timeout=secs(30))
        time.sleep(1)
        agent.fail("ls /tmp/bg-900*")
        agent.fail("systemctl list-units --all --plain --no-legend 'daffy-bg-900*' | grep -q .")

    with check("a symlink that daffy plants in <data>/bg gives no root write"):
        step = unit.removeprefix("daffy-bg-").removesuffix(".service")
        agent.succeed(f"stat -c '%U:%G %a' {OUT} | grep -x 'root:daffy-op 750'")
        agent.succeed(f"stat -c '%U %a' {OUT}/{step} | grep -x 'root 755'")
        agent.succeed(f"stat -c %U {OUT}/{step}/output {OUT}/{step}/exit_code | sort -u | grep -x root")
        agent.fail(f"ls {DATA}/bg/{step}/output")
        def daffy_sh(cmd):
            return agent.execute(f"runuser -u daffy -- sh -c {shlex.quote(cmd)} 2>&1")
        # The old attack: the unit's files as symlinks in daffy's directory.
        bad = f"{DATA}/bg/9006"
        rc, out = daffy_sh(
            f"mkdir {bad} && jq '.command = \"echo PWNED\"' {DATA}/bg/{step}/job > {bad}/job"
            f" && ln -s /etc/daffy-pwned {bad}/output && ln -s /etc/daffy-pwned-code {bad}/exit_code")
        assert rc == 0, out
        rc, out = daffy_sh(f"ln -s /etc {OUT}/9006 || mkdir {OUT}/9006")
        assert rc != 0, out
        rc, out = daffy_sh("systemctl --no-ask-password start daffy-bg-start@9006.service")
        assert rc == 0, out
        agent.wait_until_succeeds(f"grep -qx 0 {OUT}/9006/exit_code", timeout=secs(30))
        assert agent.succeed(f"cat {OUT}/9006/output") == "PWNED\n"
        agent.fail("ls /etc/daffy-pwned*")
        # A job file that is a symlink: root does not read through it.
        rc, out = daffy_sh(f"mkdir {DATA}/bg/9007 && ln -s {bad}/job {DATA}/bg/9007/job")
        assert rc == 0, out
        rc, out = daffy_sh("systemctl --no-ask-password start daffy-bg-start@9007.service")
        assert rc != 0, out
        agent.fail(f"test -e {OUT}/9007")

    with check("daffy-deploy switches generation; agentd restarts; the job lives on"):
        pid = prop("agentd", "MainPID")
        sha = "0123456789ab"
        nxt = agent.succeed("readlink -f /run/current-system/specialisation/next").strip()
        agent.succeed(
            f"mkdir -p /tmp/next && nix copy --to 'file:///tmp/next/cache?compression=zstd' {nxt} && "
            f"echo {nxt} > /tmp/next/daffy-agent-{sha}.path && "
            f"tar -I zstd -cf /tmp/next/daffy-agent-{sha}.cache.tar.zst -C /tmp/next/cache ."
        )
        out = agent.succeed(f"daffy-deploy {sha} --from /tmp/next")
        assert "agentd " in out, out
        assert agent.succeed("readlink -f /nix/var/nix/profiles/system").strip() == nxt
        agent.wait_until_succeeds(f"[ \"$(systemctl show -p MainPID --value agentd)\" != {pid} ] && systemctl is-active agentd")
        assert "DAFFY_TEST_GENERATION=2" in prop("agentd", "Environment")
        assert prop(unit, "ActiveState") == "active"
        a = agent.succeed("cat /home/agent/bg.count")
        agent.wait_until_succeeds(f"[ \"$(cat /home/agent/bg.count)\" != '{a.strip()}' ]", timeout=secs(10))

    with check("the job's result arrives after the restart"):
        agent.succeed("touch /home/agent/bg.stop")
        agent.wait_until_succeeds(f"grep -l BG-42-DONE {REQ}/*.json", timeout=secs(60))
        # Once the item is in the log, agentd removes the job's files.
        agent.wait_until_succeeds(f"! test -e {OUT}/{step} && ! test -e {DATA}/bg/{step}", timeout=secs(30))

    with check("a closure not signed by daffy.buildKey is refused; the profile does not change"):
        sha = "ba5eba11d00d"
        path = agent.succeed("echo unsigned-$RANDOM > /tmp/u && nix-store --add /tmp/u").strip()
        # nix-store --add makes a content-addressed path, which Nix takes with
        # no signature; without its CA line it is an input-addressed build.
        agent.succeed(
            f"mkdir -p /tmp/u2 && nix copy --to file:///tmp/u2/cache {path} && nix-store --delete {path} && "
            "sed -i '/^CA:/d' /tmp/u2/cache/*.narinfo && "
            f"echo {path} > /tmp/u2/daffy-agent-{sha}.path && "
            f"tar -I zstd -cf /tmp/u2/daffy-agent-{sha}.cache.tar.zst -C /tmp/u2/cache ."
        )
        before = agent.succeed("readlink /nix/var/nix/profiles/system")
        rc, out = agent.execute(f"daffy-deploy {sha} --from /tmp/u2 2>&1")
        assert rc == 1 and "not signed" in out, (rc, out)
        assert agent.succeed("readlink /nix/var/nix/profiles/system") == before

    with check("agentd --fleetd: the log reaches fleetd and survives agentd restarts"):
        assert "--fleetd http://127.0.0.1:8000" in prop("agentd", "ExecStart")
        state = replicated()
        assert state["epoch"] == 1, state

    with check("agentd --fleetd: a new version reaches definition.toml; a hand edit is overwritten"):
        text = agent.succeed("cat ${definition}") + 'loop.stop_grace = "10s"\n'
        assert fake("/fake/definition", text)["version"] == 2
        agent.wait_until_succeeds(f"grep -qx 'version = 2' {DATA}/definition.toml", timeout=secs(30))
        agent.succeed(f"echo '# hand edit' >> {DATA}/definition.toml")
        agent.wait_until_succeeds(f"! grep -q 'hand edit' {DATA}/definition.toml", timeout=secs(30))
        agent.succeed(f"stat -c '%U:%G %a' {DATA}/definition.toml | grep -x 'daffy:daffy-op 640'")
        agent.wait_until_succeeds(
            "runuser -u exedev -- daffy log --kinds alert_raised | grep -q definition_overwritten", timeout=secs(30))

    with check("agentd --fleetd: a pause and a resume from fleetd apply and are acked"):
        cmd = fake("/fake/control", json.dumps({"op": "pause", "reason": "vm test"}))["id"]
        agent.wait_until_succeeds("runuser -u exedev -- daffy status | grep -x 'activity: paused'", timeout=secs(30))
        agent.wait_until_succeeds(f"curl -sS http://127.0.0.1:8000/fake/state | jq -e '.acked | any(.id == {cmd})'", timeout=secs(30))
        fake("/fake/control", json.dumps({"op": "resume", "reason": "vm test"}))
        agent.wait_until_succeeds("runuser -u exedev -- daffy status | grep -x 'activity: idle'", timeout=secs(30))

    with check("daffy-restore before daffy restore on the fleet VM exits 1; agentd is untouched"):
        pid = prop("agentd", "MainPID")
        rc, out = agent.execute("daffy-restore 2>&1")
        assert rc == 1 and "daffy restore <agent>" in out, (rc, out)
        assert prop("agentd", "MainPID") == pid
        agent.succeed(f"! ls {DATA} | grep -q broken")

    with check("daffy-restore: agentd starts on the replica with the new epoch and replicates again"):
        state = replicated()
        restored = fake("/fake/restore", "")
        assert restored["epoch"] == 2, restored
        pid = prop("agentd", "MainPID")
        out = agent.succeed("daffy-restore")
        assert "agentd started on the replica" in out, out
        agent.succeed(f"ls {DATA} | grep -E '^agent.db.broken-[0-9TZ]+$'")
        agent.succeed(f"stat -c '%U:%G %a' {DATA}/agent.db | grep -x 'daffy:daffy-op 600'")
        agent.wait_until_succeeds(f"[ \"$(systemctl show -p MainPID --value agentd)\" != {pid} ] && systemctl is-active agentd")
        agent.wait_until_succeeds("runuser -u exedev -- daffy status")
        tool("bash", {"command": "echo restored > /home/agent/restored.txt"})
        assert agent.succeed("cat /home/agent/restored.txt").strip() == "restored"
        after = replicated()
        assert after["epoch"] == 2 and not after["restore_pending"], after
        assert after["replicated_seq"] > state["replicated_seq"], (state, after)
        assert "replication_rejected" not in daffy("log --kinds alert_raised")

    with check("SIGKILL: systemd starts agentd again within 5 s with a new agentd_started"):
        started = len(daffy("log --kinds agentd_started").splitlines())
        pid = prop("agentd", "MainPID")
        agent.succeed("systemctl kill -s KILL agentd")
        t = time.monotonic()
        agent.wait_until_succeeds(f"[ \"$(systemctl show -p MainPID --value agentd)\" != {pid} ] && [ \"$(systemctl show -p MainPID --value agentd)\" != 0 ]", timeout=secs(10))
        assert time.monotonic() - t < 6, time.monotonic() - t
        agent.wait_until_succeeds(f"[ $(runuser -u exedev -- daffy log --kinds agentd_started | wc -l) -gt {started} ]", timeout=secs(30))

    with check("an exit that needs the operator (3: no agent.db) is not restarted"):
        agent.succeed(f"systemctl stop agentd && mkdir {DATA}/aside && mv {DATA}/agent.db* {DATA}/aside/")
        agent.succeed("systemctl start agentd")
        agent.wait_until_succeeds("systemctl show -p ActiveState --value agentd | grep -x failed", timeout=secs(30))
        time.sleep(5)
        assert prop("agentd", "ActiveState") == "failed"
        assert prop("agentd", "NRestarts") == "0", prop("agentd", "NRestarts")
        assert prop("agentd", "ExecMainStatus") == "3", prop("agentd", "ExecMainStatus")
  '';
}
