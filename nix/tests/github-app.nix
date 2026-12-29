# NixOS VM test of fleetd's git proxy (spec/fleetd/github-app.md, "Path
# (option B)" and "Tests"). One node, `fleet`: the daffy module with role
# fleet and daffy.fleet.githubApp set, so fleetd.service loads the App's
# key (the RFC 9500 test key, not a secret) and serves /v1/git on 8000.
# GitHub is fake_github.py on 127.0.0.1:9100: the App API (JWT checked,
# tokens recorded) and `git http-backend` behind Basic auth with the
# tokens it minted. git runs on the node itself and sends the
# X-Exedev-Source-Vm header that exe.dev's fleetd integration would set,
# and its edge secret (fleetd/auth.md, "Edge secret"): fleetd listens on
# 127.0.0.1 only and enforces the secret, which the test makes with
# `daffy fleet edge-secret init`, then rotates and retires.
{ pkgs, daffy, module }:
let
  key = ../../crates/fleetd/src/github_app/testdata/test-key-rfc9500-testRSA2048.pem;
  public = pkgs.runCommand "github-app-public.pem" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    openssl rsa -in ${key} -pubout -out $out
  '';
  # A line of the key's base64, for the check that no log holds the key.
  keyLine = builtins.elemAt (pkgs.lib.splitString "\n" (builtins.readFile key)) 1;
  appId = 6003610;
  definition = pkgs.writeText "pm.toml" ''
    name = "pm"
    identity = "You are the github-app VM test agent."
    model = "anthropic/claude-haiku-4.5"
    provider.upstream = "amazon-bedrock"
  '';
in
pkgs.testers.runNixOSTest {
  # A hung test fails in 15 min, not the driver default of 1 h (daffy-644710).
  globalTimeout = 900;
  name = "daffy-github-app";

  nodes.fleet = {
    imports = [ module ];
    daffy = {
      role = "fleet";
      fleetVm = "daffy-fleet";
      buildKey = "daffy-builds-1:41alMp1khAJhsR9CWB6bWBklUutIxphgVXoLh4OLmaY=";
      buildsRepo = "example/daffy";
      package = daffy;
      # fleetd/auth.md, "Loopback listener" and "Edge secret" (daffy-435929):
      # fleetd on loopback only, the firewall closed, and the edge secret enforced.
      fleet.listenAddress = "127.0.0.1";
      fleet.edgeSecret.enforce = true;
      fleet.githubApp = {
        inherit appId;
        keyFile = "${key}";
        apiUrl = "http://127.0.0.1:9100";
        gitUrl = "http://127.0.0.1:9100";
      };
    };
    environment.systemPackages = [ pkgs.git pkgs.jq pkgs.curl ];
    systemd.services.fake-github = {
      wantedBy = [ "multi-user.target" ];
      path = [ pkgs.git pkgs.openssl ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_github.py} 9100 ${public} ${toString appId} /var/lib/git /var/lib/fake";
    };
  };

  testScript = ''
    import contextlib, json, re, time
    import datetime as dt

    FAKE = "/var/lib/fake"
    BARE = "/var/lib/git/o/r.git"
    URL = "http://127.0.0.1:8000/v1/git/o/r.git"
    # Set once the edge secret exists: the header the edge adds, too.
    GIT = ""
    AGENT = "http://127.0.0.1:8000/v1/git/o/r.git/info/refs?service=git-upload-pack"
    ZERO = "0" * 40

    def secs(n):
        return dt.timedelta(seconds=n)

    def daffy(args):
        return fleet.succeed(f"runuser -u exedev -- daffy {args}")

    def git(args):
        """`git <args>` in /tmp as pm's VM: (exit code, output)."""
        return fleet.execute(f"cd /tmp && GIT_TERMINAL_PROMPT=0 {GIT} {args} 2>&1")

    def records(kind):
        out = fleet.succeed(
            f"n=$(ls {FAKE}/{kind} | grep -c 'json$' || true); for i in $(seq 1 $n); do cat {FAKE}/{kind}/$i.json; echo; done")
        return [json.loads(line) for line in out.splitlines() if line]

    def events(kind):
        log = json.loads(daffy("--json fleet log"))["events"]
        return [e["payload"] for e in log if e["kind"] == kind]

    def journal():
        return fleet.succeed("journalctl -u fleetd -o cat --no-pager")

    def logged(pattern):
        """fleetd's journal once a line matches `pattern`."""
        for _ in range(50):
            lines = journal()
            if re.search(pattern, lines, re.M):
                return lines
            time.sleep(0.1)
        raise AssertionError((pattern, journal()[-4000:]))

    def dump():
        for cmd in ["journalctl -u fleetd --no-pager -n 200", "journalctl -u fake-github --no-pager -n 100"]:
            _, out = fleet.execute(f"{cmd} 2>&1")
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
    fleet.wait_for_unit("fleetd.service")
    fleet.wait_for_unit("fake-github.service")
    fleet.wait_for_open_port(8000, "127.0.0.1")
    fleet.wait_for_open_port(9100)
    def agent(auth):
        """An agent's request with `X-Exedev-Source-Vm: pm` and `auth` headers: (status, body)."""
        out = fleet.succeed(
            f"curl -sS -w '\\n%{{http_code}}' -H 'X-Exedev-Source-Vm: pm' {auth} '{AGENT}'")
        body, _, status = out.rpartition("\n")
        return int(status), body

    def restarted():
        fleet.wait_for_unit("fleetd.service")
        fleet.wait_for_open_port(8000, "127.0.0.1")

    def bearer(secret):
        return f"-H 'Authorization: Bearer {secret}'"

    with check("loopback listener: 8000 and 8001 on 127.0.0.1 only, the firewall closed"):
        fleet.wait_for_open_port(8001, "127.0.0.1")
        fleet.succeed("curl -sS -o /dev/null http://127.0.0.1:8001/")
        own = fleet.succeed("ip -4 -o addr show scope global | awk '{print $4}' | cut -d/ -f1 | head -n 1").strip()
        assert own, "the node has a global address"
        for port in [8000, 8001]:
            fleet.fail(f"curl -sS --max-time 5 -o /dev/null http://{own}:{port}/")
        fleet.fail("{ iptables-save 2>/dev/null; nft list ruleset 2>/dev/null; } | grep -E 'dport.*800[01]|dpt:800[01]'")
        cmd = fleet.succeed("systemctl show fleetd -p ExecStart")
        assert "--listen 127.0.0.1:8000" in cmd and "--public-listen 127.0.0.1:8001" in cmd, cmd

    with check("edge secret: none loaded under enforce refuses every agent request (fail closed)"):
        status, body = agent(bearer("guess"))
        assert status == 401 and "edge secret missing or wrong" in body, (status, body)
        logged(r"^fleetd: no edge secret loaded")

    with check("edge secret: init prints only the file name; only show prints the secret"):
        out = fleet.succeed("daffy fleet edge-secret init 2>&1")
        assert out.strip() == "/etc/daffy/edge-secret", out
        assert fleet.succeed("stat -c '%U:%G %a' /etc/daffy/edge-secret").strip() == "root:root 600"
        rc, out = fleet.execute("daffy fleet edge-secret init 2>&1")
        assert rc == 4 and "exists" in out, (rc, out)
        SECRET = fleet.succeed("daffy fleet edge-secret show")
        assert len(SECRET) == 64 and SECRET not in out, SECRET
        fleet.succeed("systemctl restart fleetd.service")
        restarted()
        GIT = f"git -c http.extraHeader='X-Exedev-Source-Vm: pm' -c http.extraHeader='Authorization: Bearer {SECRET}' -c user.name=pm -c user.email=pm@example.com"

    with check("edge secret: missing, wrong and duplicate get 401; the right one passes, over loopback"):
        joined = f"-H 'Authorization: Bearer guess, Bearer {SECRET}'"
        for auth in ["", bearer("guess"), f"{bearer(SECRET)} {bearer('guess')}", f"{bearer(SECRET)} {bearer(SECRET)}", joined]:
            status, body = agent(auth)
            assert status == 401 and '"edge_secret"' in body, (auth, status, body)
        status, body = agent(bearer(SECRET))
        assert status != 401 and "edge_secret" not in body, (status, body)
        logged(r"^edge_secret_refused vm=pm peer=127\.0\.0\.1:\d+ reason=duplicate values=2 enforce=true$")
        # A person (no X-Exedev-Source-Vm) is not checked: the 401 page of no login.
        out = fleet.succeed("curl -sS http://127.0.0.1:8000/")
        assert "No exe.dev login" in out, out
    # The repo o/r that the fake GitHub serves, with one commit on main.
    fleet.succeed(
        f"git init -q --bare -b main {BARE} && git init -q -b main /tmp/seed && cd /tmp/seed"
        " && echo one > README && git add README && git -c user.name=s -c user.email=s@example.com commit -qm one"
        f" && git push -q {BARE} main")
    daffy("def add pm ${definition}")

    with check("no grant: 403 names daffy git grant, and GitHub sees no request"):
        rc, out = git(f"clone -q {URL} none")
        assert rc != 0 and "daffy git grant pm o/r" in out, (rc, out)
        assert records("git") == [], records("git")
        assert records("mints") == [], records("mints")

    with check("a write grant: clone, fetch and push go through with the App's token"):
        fleet.wait_until_succeeds("runuser -u exedev -- daffy git grant pm o/r", timeout=secs(60))
        assert "o/r" in daffy("git grants"), daffy("git grants")
        rc, out = git(f"clone -q {URL} r")
        assert rc == 0, out
        rc, out = git("-C r fetch -q origin")
        assert rc == 0, out
        rc, out = git("-C r commit -q --allow-empty -m two")
        assert rc == 0, out
        rc, out = git("-C r push -q origin HEAD:refs/heads/agent/pm/x")
        assert rc == 0, out
        head = fleet.succeed("git -C /tmp/r rev-parse HEAD").strip()
        assert fleet.succeed(f"git -C {BARE} rev-parse refs/heads/agent/pm/x").strip() == head
        seen = records("git")
        assert seen, seen
        for r in seen:
            assert r["user"] == "x-access-token" and r["token"].startswith("ghs_fake"), r
        mints = records("mints")
        assert all(m["repositories"] == ["r"] for m in mints), mints
        assert any(m["permissions"]["contents"] == "write" for m in mints), mints
        granted = events("git_granted")
        assert granted and granted[-1]["access"] == "write", granted
        pushed = [p for p in events("git_pushed") if p["repo"] == "o/r"]
        want = {"ref": "refs/heads/agent/pm/x", "old": ZERO, "new": head}
        assert any(want in p["refs"] and p["status"] == 200 for p in pushed), pushed
        logged(r"^git pm POST o/r git-receive-pack 200 \d+ \d+ \d+")

    with check("a read-only grant: fetch goes through, a push gets 403"):
        daffy("git grant pm o/r --readonly")
        rc, out = git("-C r fetch -q origin")
        assert rc == 0, out
        before = len(records("git"))
        rc, out = git("-C r push -q origin HEAD:refs/heads/agent/pm/y")
        assert rc != 0 and "read-only git grant" in out, (rc, out)
        assert len(records("git")) == before, records("git")[before:]

    with check("revoke: the next fetch is refused, with the reason"):
        daffy("git revoke pm o/r --reason done")
        rc, out = git("-C r fetch -q origin")
        assert rc != 0 and "revoked by operator (done)" in out, (rc, out)
        revoked = events("git_revoked")
        assert revoked and revoked[-1]["reason"] == "done", revoked

    with check("a mint that fails: 503, one alert github_app_down, then git works again"):
        daffy("git grant pm o/r")
        fleet.succeed(f"touch {FAKE}/fail")
        rc, out = git("-C r fetch -q origin")
        assert rc != 0 and "cannot get a GitHub token" in out, (rc, out)
        rc, out = git("-C r fetch -q origin")
        assert rc != 0, out
        fleet.succeed(f"rm {FAKE}/fail")
        # A failed mint is remembered for 30 s (`github_app::tokens::FAIL_TTL`).
        time.sleep(31)
        rc, out = git("-C r fetch -q origin")
        assert rc == 0, out
        down = [a for a in events("alert") if a["code"] == "github_app_down"]
        assert len(down) == 1, down

    with check("no token or key in the journal or fleet.db; one journal line per request"):
        fleet.fail("journalctl --no-pager | grep -q ghs_fake")
        fleet.fail("grep -a -q ghs_fake /var/lib/fleetd/fleet.db*")
        fleet.fail("journalctl --no-pager | grep -qF -- '${keyLine}'")
        logged(r"^git pm GET o/r git-upload-pack 200 \d+ \d+ \d+")
        logged(r"^git pm GET o/r git-upload-pack 403 0 0 \d+")

    with check("edge secret: rotate keeps the old one until retire; no secret in a log"):
        out = fleet.succeed("daffy fleet edge-secret rotate 2>&1")
        assert SECRET not in out and "edge-secret.previous" in out, out
        restarted()
        NEW = fleet.succeed("daffy fleet edge-secret show")
        assert NEW != SECRET and len(NEW) == 64, "a new secret"
        assert NEW not in out, out
        for s in [SECRET, NEW]:
            status, body = agent(bearer(s))
            assert status != 401, (status, body)
        # Under enforce, a pass of the previous secret has a line, and fleetd
        # records the last match of each: retire refuses while the old one passes.
        logged(r"^edge_secret_ok vm=pm peer=127\.0\.0\.1:\d+ matched=previous values=1 enforce=true$")
        for name in ["current", "previous"]:
            rec = fleet.succeed(f"cat /var/lib/fleetd/edge-secret-matched-{name}").strip()
            assert rec.isdigit() and rec not in [SECRET, NEW], (name, rec)
        rc, out = fleet.execute("daffy fleet edge-secret retire 2>&1")
        assert rc == 4 and "still sends it" in out and SECRET not in out and NEW not in out, (rc, out)
        fleet.succeed("test -s /etc/daffy/edge-secret.previous")
        # Ten minutes on: the previous one has passed nothing since.
        fleet.succeed("echo $(( $(date +%s) - 700 )) > /var/lib/fleetd/edge-secret-matched-previous")
        out = fleet.succeed("daffy fleet edge-secret retire 2>&1")
        assert SECRET not in out and NEW not in out, out
        restarted()
        status, body = agent(bearer(SECRET))
        assert status == 401 and '"edge_secret"' in body, (status, body)
        status, body = agent(bearer(NEW))
        assert status != 401, (status, body)
        for s in [SECRET, NEW]:
            fleet.fail(f"journalctl --no-pager | grep -qF -- {s}")
            fleet.fail(f"grep -a -q {s} /var/lib/fleetd/fleet.db*")
  '';
}
