# NixOS VM test of run VMs (spec/fleetd/procedures.md, "Run VMs" and
# "NixOS options"; agentd/vm.md, "Roles"). Two nodes:
# - `fleet` runs the daffy module with role fleet and daffy.fleet.proc on,
#   its daffy-exe-proc integration a fake exe.dev /exec (fake_exe.py) on
#   loopback that lists VMs of every kind. At start fleetd sweeps: it removes
#   the one VM with tag daffy-proc, a name of its form and no pass, raises
#   proc_vm_orphan, and leaves every other VM.
# - `proc` runs the module with role proc: daffy-proc.service as the spec
#   gives it, no agentd.service, and the agent role's nftables rule.
# The runner itself (agentd proc) is daffy-88b574's; this test does not run it.
{ pkgs, daffy, module }:
let
  buildKey = "daffy-builds-1:41alMp1khAJhsR9CWB6bWBklUutIxphgVXoLh4OLmaY=";
  exePort = 9010;
  # [name, tag]: only daffy-fleet-r7-pass1 is the sweep's.
  vms = pkgs.writeText "vms.json" (builtins.toJSON [
    [ "daffy-fleet-r7-pass1" "daffy-proc" ]
    [ "daffy-fleet-r8-pass1" "daffy-agent" ]
    [ "pm" "daffy-proc" ]
    [ "other-r1-pass1" "daffy-proc" ]
    [ "daffy-fleet-r07-pass1" "daffy-proc" ]
  ]);
  common = {
    fleetVm = "daffy-fleet";
    inherit buildKey;
    buildsRepo = "example/daffy";
    package = daffy;
  };
in
pkgs.testers.runNixOSTest {
  globalTimeout = 900;
  name = "daffy-proc";

  nodes.fleet = {
    imports = [ module ];
    daffy = common // {
      role = "fleet";
      fleet.proc = {
        enable = true;
        exeProcUrl = "http://127.0.0.1:${toString exePort}";
        registryAuth = "/etc/daffy/registry-auth";
        maxVms = 2;
        # fake-exe may not listen yet at fleetd's first sweep.
        sweepEvery = "5s";
      };
    };
    systemd.services.fake-exe = {
      wantedBy = [ "multi-user.target" ];
      before = [ "fleetd.service" ];
      serviceConfig.ExecStart =
        "${pkgs.python3}/bin/python3 ${./fake_exe.py} ${toString exePort} ${vms} /var/lib/fake-exe.log";
    };
    environment.systemPackages = [ pkgs.jq ];
  };

  nodes.proc = {
    imports = [ module ];
    daffy = common // { role = "proc"; };
  };

  testScript = ''
    import json

    LOG = "/var/lib/fake-exe.log"

    def alerts():
        out = fleet.succeed("runuser -u exedev -- daffy --json fleet alerts")
        return [a["code"] for a in json.loads(out)["alerts"]]

    start_all()

    with subtest("fleetd gets the proc flags and the registry credential"):
        fleet.wait_for_unit("fleetd.service")
        start = fleet.succeed("systemctl show fleetd -p ExecStart --value")
        for flag in ["--proc-enable", "--fleet-vm daffy-fleet", "--proc-max-vms 2",
                     "--proc-image ghcr.io/example/daffy-proc", "--proc-sweep-every 5s",
                     "--proc-lost-after 60s", "--proc-max-file 256KB", "--proc-max-depth 3",
                     "--proc-exe-url http://127.0.0.1:${toString exePort}"]:
            assert flag in start, (flag, start)
        # No file there: SetCredential gives a blank one, a public image.
        fleet.succeed("systemctl cat fleetd | grep -F 'LoadCredential=registry-auth:/etc/daffy/registry-auth'")

    with subtest("the sweep at start removes only its own VM with no pass"):
        fleet.wait_until_succeeds(f"grep -qx 'rm daffy-fleet-r7-pass1' {LOG}", timeout=60)
        fleet.wait_until_succeeds(
            "runuser -u exedev -- daffy --json fleet alerts | jq -e '.alerts[] | select(.code == \"proc_vm_orphan\")'",
            timeout=30,
        )
        fleet.wait_until_succeeds(f"test $(grep -cx 'ls --json' {LOG}) -ge 2", timeout=30)
        sent = fleet.succeed(f"cat {LOG}").splitlines()
        assert set(sent) == {"ls --json", "rm daffy-fleet-r7-pass1"}, sent
        assert alerts().count("proc_vm_orphan") == 1, alerts()

    with subtest("the proc role runs daffy-proc.service once, as the spec gives it"):
        proc.wait_for_unit("multi-user.target")
        unit = proc.succeed("systemctl show daffy-proc -p ExecStart -p Restart -p User --value")
        assert "agentd proc --fleetd https://fleetd.int.exe.xyz --tool-user agent" in unit, unit
        assert "no" in unit.split() and "daffy" in unit.split(), unit
        proc.fail("systemctl cat agentd.service")
        proc.succeed("nft list table inet daffy")
        proc.succeed("id agent")
        root = proc.succeed("stat -c '%U:%G %a' /var/lib/daffy-proc").strip()
        assert root == "daffy:agent 710", root
  '';
}
