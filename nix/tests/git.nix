# NixOS VM test of the git relay (spec/agentd/git.md, "Tests"). Two nodes:
# - `agent` runs the daffy module with role agent and the default
#   daffy.git.*: daffy-git-relay.service, /etc/gitconfig, and the tool
#   user's git author from daffy-provision. A fake fleetd on the node
#   serves its definition and a scripted model (fake_fleet.py), so git runs
#   in a real `bash` step, as uid agent.
# - `edge` stands in for exe.dev's integration host 169.254.169.254: DNS
#   for *.int.exe.xyz, and the `github` integration on 443 (fake_git.py:
#   `git http-backend` over https, with a test CA that the agent trusts,
#   recording each request's headers). As on exe.dev, the agent's nftables
#   rule lets only root and daffy reach it.
{ pkgs, daffy, module }:
let
  edgeIp = "169.254.169.254";
  definition = pkgs.writeText "definition.toml" ''
    name = "agent-test"
    identity = "You are the git VM test agent."
    model = "anthropic/claude-haiku-4.5"
    provider.upstream = "amazon-bedrock"
    provider.base_url = "http://127.0.0.1:8000"
    tools.workdir = "/home/agent"
    state.path = "/home/agent/state.md"
    tools.enabled = ["read", "write", "edit", "bash"]
  '';
  # The edge's TLS: a test CA and its cert for github.int.exe.xyz.
  tls = pkgs.runCommand "github-tls" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    mkdir $out && cd $out
    key() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1"; }
    key ca.key
    key github.key
    printf '%s\n' basicConstraints=critical,CA:TRUE keyUsage=critical,keyCertSign > ca.ext
    printf '%s\n' subjectAltName=DNS:github.int.exe.xyz basicConstraints=CA:FALSE \
      keyUsage=critical,digitalSignature extendedKeyUsage=serverAuth > github.ext
    openssl req -new -key ca.key -subj /CN=edge-test-ca \
      | openssl x509 -req -signkey ca.key -days 3650 -extfile ca.ext -out ca.pem
    openssl req -new -key github.key -subj /CN=github.int.exe.xyz \
      | openssl x509 -req -CA ca.pem -CAkey ca.key -set_serial 2 -days 3650 \
          -extfile github.ext -out github.pem
  '';
in
pkgs.testers.runNixOSTest {
  # A hung test fails in 15 min, not the driver default of 1 h (daffy-644710).
  globalTimeout = 900;
  name = "daffy-git";

  nodes.edge = {
    networking.firewall.enable = false;
    services.dnsmasq = {
      enable = true;
      resolveLocalQueries = false;
      settings = {
        no-resolv = true;
        address = [ "/int.exe.xyz/${edgeIp}" ];
      };
    };
    environment.systemPackages = [ pkgs.git ];
    # The 200 MB push lands here.
    virtualisation.diskSize = 4096;
    systemd.services.fake-git = {
      wantedBy = [ "multi-user.target" ];
      path = [ pkgs.git ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_git.py} 443 ${tls}/github.pem ${tls}/github.key /var/lib/git /var/lib/fake/git";
    };
  };

  nodes.agent = {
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
    # The 200 MB push: the file, its object and the pack.
    virtualisation.diskSize = 4096;
    networking.nameservers = [ edgeIp ];
    security.pki.certificateFiles = [ "${tls}/ca.pem" ];
    environment.systemPackages = [ pkgs.jq ];

    # Test only: the fake model checks no key, but agentd needs one to call it.
    systemd.services.agentd.environment.OPENROUTER_API_KEY = "test-key-not-a-secret";
    systemd.services.fake-fleet = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_fleet.py} 8000 ${definition} /var/lib/fake/requests /var/lib/daffy/agent.db";
    };
  };

  testScript = ''
    import base64, contextlib, json, re, shlex, time
    import datetime as dt

    REQ = "/var/lib/fake/requests"
    SEEN = "/var/lib/fake/git"
    BARE = "/var/lib/git/o/r.git"
    UP = "https://github.int.exe.xyz"
    RELAY = "http://127.0.0.1:7418"
    AUTHOR = "agent <agent@agents.daffy.invalid>"
    REFUSED = "daffy git relay: only git clone, fetch and push go through."

    def secs(n):
        return dt.timedelta(seconds=n)

    def daffy(args):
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

    def as_agent(cmd):
        """`cmd` as uid agent, outside agentd: (exit code, output)."""
        return agent.execute(f"runuser -u agent -- sh -c {shlex.quote(cmd)} 2>&1")

    def seen():
        """The requests the fake github got, in order."""
        out = edge.succeed(
            f"n=$(ls {SEEN} | grep -c 'json$'); for i in $(seq 1 $n); do cat {SEEN}/$i.json; echo; done")
        return [json.loads(line) for line in out.splitlines() if line]

    def headers(r):
        return {k: v for k, v in r["headers"]}

    def journal():
        return agent.succeed("journalctl -u daffy-git-relay -o cat --no-pager")

    def logged(pattern):
        """The relay's journal once a line matches `pattern`: journald may
        not have its last line yet when git or curl exits."""
        for _ in range(50):
            lines = journal()
            if re.search(pattern, lines, re.M):
                return lines
            time.sleep(0.1)
        raise AssertionError((pattern, journal()))

    def prop(unit, p):
        return agent.succeed(f"systemctl show -p {p} --value {unit}").strip()

    def dump():
        for m, cmd in [
            (agent, "journalctl -u agentd -u daffy-git-relay --no-pager -n 200"),
            (agent, "systemctl status --no-pager --full agentd daffy-git-relay"),
            (edge, "journalctl -u fake-git --no-pager -n 100"),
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
    # The edge's address, as in agent.nix: wait for eth1, then route to it.
    for m in (edge, agent):
        m.wait_for_unit("network.target")
        m.wait_until_succeeds("ip -o link show dev eth1 up | grep -q eth1")
    edge.succeed("ip addr replace ${edgeIp}/32 dev eth1")
    agent.succeed("ip route replace ${edgeIp}/32 dev eth1")
    edge.wait_for_unit("dnsmasq.service")
    edge.wait_for_open_port(443)
    # The repo o/r that the integration serves, with one commit on main.
    edge.succeed(
        f"git init -q --bare -b main {BARE} && git init -q -b main /tmp/seed && cd /tmp/seed"
        " && echo one > README && git add README && git -c user.name=s -c user.email=s@example.com commit -qm one"
        f" && git push -q {BARE} main")
    agent.wait_for_unit("multi-user.target")
    agent.wait_for_open_port(8000)

    with check("the relay runs as daffy and listens on 127.0.0.1 only"):
        agent.wait_for_unit("daffy-git-relay.service")
        agent.wait_for_open_port(7418)
        assert prop("daffy-git-relay", "User") == "daffy"
        assert prop("daffy-git-relay", "Restart") == "always"
        assert f"--upstream {UP}" in prop("daffy-git-relay", "ExecStart")
        listening = agent.succeed("ss -Htln 'sport = :7418'").split("\n")
        listening = [line.split()[3] for line in listening if line.strip()]
        assert listening == ["127.0.0.1:7418"], listening

    with check("/etc/gitconfig sends the integration's URLs to the relay and sets no credential helper"):
        rc, out = as_agent(f"git config --system --get url.{RELAY}/.insteadof")
        assert rc == 0 and out.strip() == f"{UP}/", (rc, out)
        rc, out = as_agent("git config --system --get-all credential.helper")
        assert rc == 0 and out.strip() == "", (rc, out)

    with check("daffy-provision writes the tool user's git author"):
        agent.succeed("daffy-provision")
        agent.wait_for_unit("agentd.service")
        # The unit is active before agentd listens: wait for the control
        # socket, or the first `daffy send` below races it and fails with
        # "agentd is not running: there is no socket" (daffy-06d605).
        agent.wait_until_succeeds("runuser -u exedev -- daffy status", timeout=secs(30))
        agent.succeed("stat -c '%U:%G %a' /home/agent/.gitconfig | grep -x 'agent:agent 644'")
        rc, out = as_agent("git config --global user.name && git config --global user.email")
        assert rc == 0 and out.split() == ["agent", "agent@agents.daffy.invalid"], (rc, out)

    with check("a bash step clones, pushes and fetches through the relay"):
        tool("bash", {"command": f"""
          {{ git clone -q {UP}/o/r.git && cd r && echo two >> README && git commit -qam two &&
            git push -q origin HEAD:refs/heads/agent/test && git config remote.origin.url > ../origin.txt &&
            git remote get-url origin > ../effective.txt &&
            git log -1 --format='%an <%ae>' > ../author.txt && git rev-parse HEAD > ../head.txt &&
            echo GIT-OK > ../git.ok; }} > /home/agent/git.log 2>&1"""})
        agent.succeed("test -e /home/agent/git.ok || { cat /home/agent/git.log; false; }")
        # The remote stays the integration's URL: insteadOf rewrites it on the
        # way (get-url shows the rewritten one).
        assert agent.succeed("cat /home/agent/origin.txt").strip() == f"{UP}/o/r.git"
        assert agent.succeed("cat /home/agent/effective.txt").strip() == f"{RELAY}/o/r.git"
        # The author from daffy-provision: GIT_CONFIG_GLOBAL, as a tool's HOME is daffy's.
        assert agent.succeed("cat /home/agent/author.txt").strip() == AUTHOR
        head = agent.succeed("cat /home/agent/head.txt").strip()
        assert edge.succeed(f"git -C {BARE} rev-parse refs/heads/agent/test").strip() == head
        main = edge.succeed(
            "cd /tmp/seed && echo three >> README && git -c user.name=s -c user.email=s@example.com commit -qam three"
            f" && git push -q {BARE} main && git rev-parse HEAD").strip()
        tool("bash", {"command": "cd r && git fetch -q origin && git rev-parse origin/main > ../fetched.txt 2>&1"})
        assert agent.succeed("cat /home/agent/fetched.txt").strip() == main
        for line in ["GET o/r git-upload-pack 200", "POST o/r git-upload-pack 200",
                     "GET o/r git-receive-pack 200", "POST o/r git-receive-pack 200"]:
            logged(rf"^git-relay {line} \d+ \d+ \d+$")
        assert all(headers(r)["host"] == "github.int.exe.xyz" for r in seen())

    with check("the relay sets Host itself, drops Authorization, Cookie and WWW-Authenticate"):
        before = len(seen())
        rc, out = as_agent(
            "curl -sS -D - -o /dev/null -H 'Host: fleetd.int.exe.xyz' -H 'Authorization: Basic eDp5'"
            " -H 'Cookie: session=x' -H 'Proxy-Authorization: Basic eDp5'"
            f" '{RELAY}/o/r.git/info/refs?service=git-upload-pack'")
        assert rc == 0 and out.startswith("HTTP/1.1 200"), (rc, out)
        assert "www-authenticate" not in out.lower(), out
        got = seen()
        assert len(got) == before + 1, got[before:]
        h = headers(got[before])
        assert h["host"] == "github.int.exe.xyz", h
        for name in ["authorization", "cookie", "proxy-authorization"]:
            assert name not in h, (name, h)
        # The fake does send one: the relay is what drops it.
        out = agent.succeed(f"curl -sS -D - -o /dev/null '{UP}/o/r.git/info/refs?service=git-upload-pack'")
        assert "www-authenticate" in out.lower(), out

    with check("a request that is not git's gets 403 and reaches no upstream"):
        before = len(seen())
        for method, path in [
            ("GET", "/api/v3/user"),
            ("GET", "/repos/o/r"),
            ("GET", "/o/r/info/refs?service=git-upload-pack"),
            ("POST", "/o/r.git/git-upload-pack/../x"),
            ("GET", "/o/r.git/info/refs?service=git-upload-archive"),
        ]:
            rc, out = as_agent(f"curl -sS --path-as-is -X {method} -w '\n%{{http_code}}' '{RELAY}{path}'")
            body, _, code = out.rpartition("\n")
            assert rc == 0 and code == "403" and body.startswith(REFUSED), (path, rc, out)
            line = rf"^git-relay {method} {re.escape(path.split('?')[0])} - 403 0 0 \d+$"
            logged(line)
        time.sleep(1)
        assert len(seen()) == before, seen()[before:]

    with check("an upstream 404 passes through, and the journal says which integration to attach"):
        rc, out = as_agent(f"GIT_TERMINAL_PROMPT=0 git ls-remote {UP}/o/missing.git")
        assert rc != 0 and "not found" in out, (rc, out)
        hint = ("hint: attach a github integration for o/missing: ssh exe.dev integrations add github"
                " --name github-agent --repository o/missing --attach vm:agent")
        logged(rf"^git-relay GET o/missing git-upload-pack 404 0 \d+ \d+ {re.escape(hint)}$")

    with check("uid agent still cannot reach the integration host: git gets there only through the relay"):
        for url in [f"{UP}/o/r.git/info/refs?service=git-upload-pack", "https://${edgeIp}:443/"]:
            rc, out = as_agent(f"curl -sSk --max-time 5 -o /dev/null '{url}'")
            assert rc == 7, (url, rc, out)
        rc, out = as_agent(f"GIT_CONFIG_NOSYSTEM=1 git ls-remote {UP}/o/r.git")
        assert rc != 0 and "Failed to connect" in out, (rc, out)
        agent.succeed(f"runuser -u daffy -- curl -sS --max-time 5 -o /dev/null '{UP}/o/r.git/info/refs?service=git-upload-pack'")

    with check("SIGKILL: systemd starts the relay again; a 200 MB push holds its memory under 64 MB"):
        pid = prop("daffy-git-relay", "MainPID")
        agent.succeed("systemctl kill -s KILL daffy-git-relay")
        agent.wait_until_succeeds(
            f"p=$(systemctl show -p MainPID --value daffy-git-relay); [ $p != {pid} ] && [ $p != 0 ]", timeout=secs(10))
        agent.wait_for_open_port(7418)
        pid = prop("daffy-git-relay", "MainPID")
        rc, out = as_agent(
            "cd /home/agent/r && head -c 200M /dev/urandom > big && git add big && git commit -qm big"
            " && git push -q origin HEAD:refs/heads/agent/big && git rev-parse HEAD")
        assert rc == 0, out
        assert edge.succeed(f"git -C {BARE} rev-parse refs/heads/agent/big").strip() == out.strip().splitlines()[-1]
        big = r"^git-relay POST o/r git-receive-pack 200 (\d{9,}) \d+ \d+$"
        up = re.findall(big, logged(big), re.M)
        assert up and int(up[-1]) > 200 * 1024 * 1024, up
        peak = agent.succeed(f"grep VmHWM /proc/{pid}/status").split()
        assert int(peak[1]) < 64 * 1024, peak
  '';
}
